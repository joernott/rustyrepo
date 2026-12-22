//! Release monitors and acknowledged "needs attention" entries.

use serde::Serialize;
use serde_json::Value;
use sqlx::FromRow;

use crate::{Db, DbError, Result, from_json, to_json};

#[derive(Debug, Clone, Serialize)]
pub struct MonitorRow {
    pub id: i64,
    pub name: String,
    pub spec: Value,
    pub created_at: i64,
    pub updated_at: i64,
    pub checked_at: Option<i64>,
    pub latest_version: Option<String>,
    pub latest_tag: Option<String>,
    /// Release assets of the latest version: `[{name, url}]`.
    pub assets: Value,
    pub error: Option<String>,
    pub failing_since: Option<i64>,
    pub handled_version: Option<String>,
    pub handled_at: Option<i64>,
    pub handled_by: Option<String>,
}

#[derive(FromRow)]
struct Raw {
    id: i64,
    name: String,
    spec: String,
    created_at: i64,
    updated_at: i64,
    checked_at: Option<i64>,
    latest_version: Option<String>,
    latest_tag: Option<String>,
    assets: Option<String>,
    error: Option<String>,
    failing_since: Option<i64>,
    handled_version: Option<String>,
    handled_at: Option<i64>,
    handled_by: Option<String>,
}

impl TryFrom<Raw> for MonitorRow {
    type Error = DbError;
    fn try_from(r: Raw) -> Result<Self> {
        Ok(Self {
            id: r.id,
            name: r.name,
            spec: from_json("monitor.spec", &r.spec)?,
            created_at: r.created_at,
            updated_at: r.updated_at,
            checked_at: r.checked_at,
            latest_version: r.latest_version,
            latest_tag: r.latest_tag,
            assets: match r.assets {
                Some(a) => from_json("monitor.assets", &a)?,
                None => Value::Array(Vec::new()),
            },
            error: r.error,
            failing_since: r.failing_since,
            handled_version: r.handled_version,
            handled_at: r.handled_at,
            handled_by: r.handled_by,
        })
    }
}

macro_rules! monitor_cols {
    () => {
        "id, name, spec, created_at, updated_at, checked_at, latest_version, latest_tag, assets, \
         error, failing_since, handled_version, handled_at, handled_by"
    };
}

/// What a check found.
pub enum CheckResult<'a> {
    Found { version: &'a str, tag: &'a str, assets: &'a Value },
    Failed(&'a str),
}

impl Db {
    pub async fn upsert_monitor(&self, name: &str, spec: &Value) -> Result<i64> {
        let t = rr_core::time::now();
        let id: (i64,) = sqlx::query_as(
            "INSERT INTO monitor (name, spec, created_at, updated_at) VALUES (?, ?, ?, ?)
             ON CONFLICT(name) DO UPDATE SET spec = excluded.spec, updated_at = excluded.updated_at
             RETURNING id",
        )
        .bind(name)
        .bind(to_json(spec))
        .bind(t)
        .bind(t)
        .fetch_one(&self.pool)
        .await?;
        Ok(id.0)
    }

    pub async fn monitors(&self) -> Result<Vec<MonitorRow>> {
        let rows: Vec<Raw> = sqlx::query_as(concat!("SELECT ", monitor_cols!(), " FROM monitor ORDER BY name"))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub async fn monitor(&self, name: &str) -> Result<MonitorRow> {
        let row: Option<Raw> = sqlx::query_as(concat!("SELECT ", monitor_cols!(), " FROM monitor WHERE name = ?"))
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        row.ok_or_else(|| DbError::NotFound(format!("monitor {name}")))?.try_into()
    }

    pub async fn delete_monitor(&self, name: &str) -> Result<()> {
        let r = sqlx::query("DELETE FROM monitor WHERE name = ?").bind(name).execute(&self.pool).await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!("monitor {name}")));
        }
        sqlx::query("DELETE FROM system_schedule WHERE name = ?")
            .bind(format!("monitor:{name}"))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Records a check. A failure keeps what was found before and the time
    /// the failures started.
    pub async fn record_monitor_check(&self, name: &str, result: CheckResult<'_>) -> Result<()> {
        let t = rr_core::time::now();
        let q = match result {
            CheckResult::Found { version, tag, assets } => sqlx::query(
                "UPDATE monitor SET checked_at = ?, latest_version = ?, latest_tag = ?, assets = ?,
                   error = NULL, failing_since = NULL WHERE name = ?",
            )
            .bind(t)
            .bind(version)
            .bind(tag)
            .bind(to_json(assets)),
            CheckResult::Failed(error) => sqlx::query(
                "UPDATE monitor SET checked_at = ?, error = ?, failing_since = COALESCE(failing_since, ?)
                 WHERE name = ?",
            )
            .bind(t)
            .bind(error)
            .bind(t),
        };
        q.bind(name).execute(&self.pool).await?;
        Ok(())
    }

    /// The version's action ran, or someone acknowledged it.
    pub async fn set_monitor_handled(&self, name: &str, version: &str, by: &str) -> Result<()> {
        sqlx::query(
            "UPDATE monitor SET handled_version = ?, handled_at = ?, handled_by = ?, error = NULL, failing_since = NULL
             WHERE name = ?",
        )
        .bind(version)
        .bind(rr_core::time::now())
        .bind(by)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// An action failed: shown like a failed check.
    pub async fn set_monitor_error(&self, name: &str, error: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE monitor SET error = ?,
               failing_since = CASE WHEN ? IS NULL THEN NULL ELSE COALESCE(failing_since, ?) END
             WHERE name = ?",
        )
        .bind(error)
        .bind(error)
        .bind(rr_core::time::now())
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn ack_attention(&self, key: &str, by: &str) -> Result<()> {
        sqlx::query("INSERT OR REPLACE INTO attention_ack (key, acked_at, acked_by) VALUES (?, ?, ?)")
            .bind(key)
            .bind(rr_core::time::now())
            .bind(by)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn acked_attention(&self) -> Result<std::collections::HashSet<String>> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT key FROM attention_ack").fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Acknowledgements older than `before` (their entries are long gone).
    pub async fn purge_attention_acks(&self, before: i64) -> Result<u64> {
        let r = sqlx::query("DELETE FROM attention_ack WHERE acked_at < ?").bind(before).execute(&self.pool).await?;
        Ok(r.rows_affected())
    }
}
