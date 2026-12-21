//! Typed access to the tables. Specs are kept as JSON values here; the
//! configuration model in `rr-core::model` gives them meaning.

use serde::Serialize;
use serde_json::Value;
use sqlx::FromRow;

use crate::{Db, DbError, Result, from_json, to_json};

fn now() -> i64 {
    rr_core::time::now()
}

// ---------------------------------------------------------------- remotes

#[derive(Debug, Clone, Serialize)]
pub struct RemoteRow {
    pub id: i64,
    pub name: String,
    pub format: String,
    pub spec: Value,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(FromRow)]
struct RawNamed {
    id: i64,
    name: String,
    format: String,
    spec: String,
    created_at: i64,
    updated_at: i64,
}

impl TryFrom<RawNamed> for RemoteRow {
    type Error = DbError;
    fn try_from(r: RawNamed) -> Result<Self> {
        Ok(Self {
            id: r.id,
            name: r.name,
            format: r.format,
            spec: from_json("remote.spec", &r.spec)?,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

impl Db {
    /// Inserts or updates a remote by name. Returns its id.
    pub async fn upsert_remote(&self, name: &str, format: &str, spec: &Value) -> Result<i64> {
        let t = now();
        let id: (i64,) = sqlx::query_as(
            "INSERT INTO remote (name, format, spec, created_at, updated_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(name) DO UPDATE SET format = excluded.format, spec = excluded.spec,
               updated_at = excluded.updated_at
             RETURNING id",
        )
        .bind(name)
        .bind(format)
        .bind(to_json(spec))
        .bind(t)
        .bind(t)
        .fetch_one(&self.pool)
        .await?;
        Ok(id.0)
    }

    pub async fn remotes(&self) -> Result<Vec<RemoteRow>> {
        let rows: Vec<RawNamed> =
            sqlx::query_as("SELECT id, name, format, spec, created_at, updated_at FROM remote ORDER BY name")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub async fn remote(&self, name: &str) -> Result<RemoteRow> {
        let row: Option<RawNamed> =
            sqlx::query_as("SELECT id, name, format, spec, created_at, updated_at FROM remote WHERE name = ?")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        row.ok_or_else(|| DbError::NotFound(format!("remote {name}")))?.try_into()
    }

    pub async fn delete_remote(&self, name: &str) -> Result<()> {
        let r = sqlx::query("DELETE FROM remote WHERE name = ?").bind(name).execute(&self.pool).await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!("remote {name}")));
        }
        Ok(())
    }
}

// ----------------------------------------------------------- repositories

#[derive(Debug, Clone, Serialize)]
pub struct RepositoryRow {
    pub id: i64,
    pub name: String,
    pub format: String,
    pub strategy: String,
    pub spec: Value,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(FromRow)]
struct RawRepo {
    id: i64,
    name: String,
    format: String,
    strategy: String,
    spec: String,
    created_at: i64,
    updated_at: i64,
}

impl TryFrom<RawRepo> for RepositoryRow {
    type Error = DbError;
    fn try_from(r: RawRepo) -> Result<Self> {
        Ok(Self {
            id: r.id,
            name: r.name,
            format: r.format,
            strategy: r.strategy,
            spec: from_json("repository.spec", &r.spec)?,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

macro_rules! repo_cols {
    () => {
        "id, name, format, strategy, spec, created_at, updated_at"
    };
}

impl Db {
    pub async fn upsert_repository(&self, name: &str, format: &str, strategy: &str, spec: &Value) -> Result<i64> {
        let t = now();
        let id: (i64,) = sqlx::query_as(
            "INSERT INTO repository (name, format, strategy, spec, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(name) DO UPDATE SET format = excluded.format, strategy = excluded.strategy,
               spec = excluded.spec, updated_at = excluded.updated_at
             RETURNING id",
        )
        .bind(name)
        .bind(format)
        .bind(strategy)
        .bind(to_json(spec))
        .bind(t)
        .bind(t)
        .fetch_one(&self.pool)
        .await?;
        Ok(id.0)
    }

    pub async fn repositories(&self) -> Result<Vec<RepositoryRow>> {
        let rows: Vec<RawRepo> = sqlx::query_as(concat!("SELECT ", repo_cols!(), " FROM repository ORDER BY name"))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub async fn repository(&self, name: &str) -> Result<RepositoryRow> {
        let row: Option<RawRepo> = sqlx::query_as(concat!("SELECT ", repo_cols!(), " FROM repository WHERE name = ?"))
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        row.ok_or_else(|| DbError::NotFound(format!("repository {name}")))?.try_into()
    }

    pub async fn repository_by_id(&self, id: i64) -> Result<RepositoryRow> {
        let row: Option<RawRepo> = sqlx::query_as(concat!("SELECT ", repo_cols!(), " FROM repository WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.ok_or_else(|| DbError::NotFound(format!("repository #{id}")))?.try_into()
    }

    pub async fn delete_repository(&self, name: &str) -> Result<()> {
        let r = sqlx::query("DELETE FROM repository WHERE name = ?").bind(name).execute(&self.pool).await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!("repository {name}")));
        }
        Ok(())
    }
}

// -------------------------------------------------------------- snapshots

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct SnapshotRow {
    pub id: i64,
    pub repository_id: i64,
    pub created_at: i64,
    pub job_id: Option<i64>,
    pub upstream_token: Option<String>,
    pub file_count: i64,
    pub total_size: i64,
    #[sqlx(json)]
    pub summary: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
pub struct SnapshotEntry {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub kind: String,
}

macro_rules! snap_cols {
    () => {
        "id, repository_id, created_at, job_id, upstream_token, file_count, total_size, summary"
    };
}

impl Db {
    /// Stores a complete snapshot in one transaction.
    pub async fn create_snapshot(
        &self,
        repository_id: i64,
        job_id: Option<i64>,
        upstream_token: Option<&str>,
        summary: &Value,
        entries: &[SnapshotEntry],
    ) -> Result<i64> {
        let mut tx = self.pool.begin().await?;
        let total: i64 = entries.iter().map(|e| e.size).sum();
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO snapshot (repository_id, created_at, job_id, upstream_token, file_count, total_size, summary)
             VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(repository_id)
        .bind(now())
        .bind(job_id)
        .bind(upstream_token)
        .bind(entries.len() as i64)
        .bind(total)
        .bind(to_json(summary))
        .fetch_one(&mut *tx)
        .await?;
        // Multi-row inserts in chunks; SQLite allows 32766 variables.
        for chunk in entries.chunks(1000) {
            let mut qb = sqlx::QueryBuilder::new("INSERT INTO snapshot_entry (snapshot_id, path, sha256, size, kind) ");
            qb.push_values(chunk, |mut b, e| {
                b.push_bind(id).push_bind(&e.path).push_bind(&e.sha256).push_bind(e.size).push_bind(&e.kind);
            });
            qb.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    pub async fn snapshots(&self, repository_id: i64) -> Result<Vec<SnapshotRow>> {
        Ok(sqlx::query_as(concat!("SELECT ", snap_cols!(), " FROM snapshot WHERE repository_id = ? ORDER BY id DESC"))
            .bind(repository_id)
            .fetch_all(&self.pool)
            .await?)
    }

    pub async fn snapshot(&self, id: i64) -> Result<SnapshotRow> {
        sqlx::query_as(concat!("SELECT ", snap_cols!(), " FROM snapshot WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("snapshot #{id}")))
    }

    pub async fn latest_snapshot(&self, repository_id: i64) -> Result<Option<SnapshotRow>> {
        Ok(sqlx::query_as(concat!(
            "SELECT ",
            snap_cols!(),
            " FROM snapshot WHERE repository_id = ? ORDER BY id DESC LIMIT 1"
        ))
        .bind(repository_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn snapshot_entries(&self, snapshot_id: i64) -> Result<Vec<SnapshotEntry>> {
        Ok(sqlx::query_as("SELECT path, sha256, size, kind FROM snapshot_entry WHERE snapshot_id = ? ORDER BY path")
            .bind(snapshot_id)
            .fetch_all(&self.pool)
            .await?)
    }

    /// Deletes a snapshot unless a publication still points at it.
    pub async fn delete_snapshot(&self, id: i64) -> Result<()> {
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM publication WHERE snapshot_id = ?")
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
        if n > 0 {
            return Err(DbError::Conflict(format!("snapshot #{id} is published")));
        }
        sqlx::query("DELETE FROM snapshot WHERE id = ?").bind(id).execute(&self.pool).await?;
        Ok(())
    }

    /// All blob ids referenced by any snapshot (input for garbage collection).
    pub async fn referenced_blobs(&self) -> Result<std::collections::HashSet<String>> {
        let rows: Vec<(String,)> = sqlx::query_as("SELECT sha256 FROM snapshot_entry UNION SELECT sha256 FROM upload")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// Referenced blobs and bytes per repository (all snapshots plus
    /// uploads); `exclusive_bytes` counts blobs no other repository uses,
    /// i.e. roughly what deleting the repository would free.
    pub async fn usage_by_repository(&self) -> Result<Vec<RepositoryUsage>> {
        Ok(sqlx::query_as(
            "WITH refs AS (
                 SELECT s.repository_id AS repo, e.sha256 AS sha256, e.size AS size
                   FROM snapshot_entry e JOIN snapshot s ON s.id = e.snapshot_id
                 UNION
                 SELECT repository_id, sha256, size FROM upload),
             owners AS (SELECT sha256, COUNT(DISTINCT repo) AS n FROM refs GROUP BY sha256)
             SELECT r.name AS name,
                    (SELECT COUNT(*) FROM snapshot WHERE repository_id = r.id) AS snapshots,
                    COUNT(refs.sha256) AS blobs,
                    COALESCE(SUM(refs.size), 0) AS bytes,
                    COALESCE(SUM(CASE WHEN o.n = 1 THEN refs.size ELSE 0 END), 0) AS exclusive_bytes
               FROM repository r
               LEFT JOIN refs ON refs.repo = r.id
               LEFT JOIN owners o ON o.sha256 = refs.sha256
              GROUP BY r.id ORDER BY r.name",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Distinct referenced blobs and their total size.
    pub async fn referenced_totals(&self) -> Result<(i64, i64)> {
        Ok(sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM (
                 SELECT sha256, MAX(size) AS size FROM (
                     SELECT sha256, size FROM snapshot_entry UNION ALL SELECT sha256, size FROM upload)
                 GROUP BY sha256)",
        )
        .fetch_one(&self.pool)
        .await?)
    }
}

#[derive(Debug, Clone, Serialize, FromRow, PartialEq, Eq)]
pub struct RepositoryUsage {
    pub name: String,
    pub snapshots: i64,
    pub blobs: i64,
    pub bytes: i64,
    pub exclusive_bytes: i64,
}

// ------------------------------------------------------------ skip list

#[derive(Debug, Clone, Serialize, FromRow, PartialEq, Eq)]
pub struct SkipEntry {
    pub path: String,
    pub reason: String,
    pub status: Option<i64>,
    pub first_seen: i64,
    pub last_checked: i64,
}

impl Db {
    pub async fn skip_entries(&self, remote_id: i64) -> Result<Vec<SkipEntry>> {
        Ok(sqlx::query_as(
            "SELECT path, reason, status, first_seen, last_checked FROM skip_entry WHERE remote_id = ? ORDER BY path",
        )
        .bind(remote_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Records that `path` was inaccessible now.
    pub async fn record_skip(&self, remote_id: i64, path: &str, reason: &str, status: Option<i64>) -> Result<()> {
        let t = now();
        sqlx::query(
            "INSERT INTO skip_entry (remote_id, path, reason, status, first_seen, last_checked) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(remote_id, path) DO UPDATE SET reason = excluded.reason, status = excluded.status,
               last_checked = excluded.last_checked",
        )
        .bind(remote_id)
        .bind(path)
        .bind(reason)
        .bind(status)
        .bind(t)
        .bind(t)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn clear_skip(&self, remote_id: i64, path: &str) -> Result<()> {
        sqlx::query("DELETE FROM skip_entry WHERE remote_id = ? AND path = ?")
            .bind(remote_id)
            .bind(path)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Forces a recheck of all skipped packages at the next sync.
    pub async fn expire_skips(&self, remote_id: i64) -> Result<u64> {
        let r = sqlx::query("UPDATE skip_entry SET last_checked = 0 WHERE remote_id = ?")
            .bind(remote_id)
            .execute(&self.pool)
            .await?;
        Ok(r.rows_affected())
    }
}

// ----------------------------------------------------------- publications

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct PublicationRow {
    pub id: i64,
    pub repository_id: i64,
    pub path: String,
    pub follow_latest: bool,
    pub snapshot_id: Option<i64>,
    pub tree: Option<String>,
    pub published_at: Option<i64>,
}

macro_rules! pub_cols {
    () => {
        "id, repository_id, path, follow_latest, snapshot_id, tree, published_at"
    };
}

impl Db {
    /// Declares a publication (path is the key). Keeps its current snapshot.
    pub async fn upsert_publication(&self, repository_id: i64, path: &str, follow_latest: bool) -> Result<i64> {
        let existing: Option<(i64, i64)> = sqlx::query_as("SELECT id, repository_id FROM publication WHERE path = ?")
            .bind(path)
            .fetch_optional(&self.pool)
            .await?;
        if let Some((id, repo)) = existing {
            if repo != repository_id {
                return Err(DbError::Conflict(format!("publication path {path} belongs to another repository")));
            }
            sqlx::query("UPDATE publication SET follow_latest = ? WHERE id = ?")
                .bind(follow_latest)
                .bind(id)
                .execute(&self.pool)
                .await?;
            return Ok(id);
        }
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO publication (repository_id, path, follow_latest) VALUES (?, ?, ?) RETURNING id",
        )
        .bind(repository_id)
        .bind(path)
        .bind(follow_latest)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn publications(&self, repository_id: Option<i64>) -> Result<Vec<PublicationRow>> {
        let q = match repository_id {
            Some(_) => concat!("SELECT ", pub_cols!(), " FROM publication WHERE repository_id = ? ORDER BY path"),
            None => concat!("SELECT ", pub_cols!(), " FROM publication ORDER BY path"),
        };
        let mut q = sqlx::query_as(q);
        if let Some(r) = repository_id {
            q = q.bind(r);
        }
        Ok(q.fetch_all(&self.pool).await?)
    }

    pub async fn publication(&self, path: &str) -> Result<PublicationRow> {
        sqlx::query_as(concat!("SELECT ", pub_cols!(), " FROM publication WHERE path = ?"))
            .bind(path)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| DbError::NotFound(format!("publication {path}")))
    }

    pub async fn set_publication_target(&self, id: i64, snapshot_id: i64, tree: &str) -> Result<()> {
        sqlx::query("UPDATE publication SET snapshot_id = ?, tree = ?, published_at = ? WHERE id = ?")
            .bind(snapshot_id)
            .bind(tree)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn delete_publication(&self, path: &str) -> Result<PublicationRow> {
        let p = self.publication(path).await?;
        sqlx::query("DELETE FROM publication WHERE id = ?").bind(p.id).execute(&self.pool).await?;
        Ok(p)
    }

    /// Tree directory names still in use by publications.
    pub async fn trees_in_use(&self) -> Result<std::collections::HashSet<String>> {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT tree FROM publication WHERE tree IS NOT NULL").fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }
}

// ------------------------------------------------------------------ jobs

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Succeeded,
    Warning,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Warning => "warning",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
    pub fn is_finished(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

impl std::str::FromStr for JobState {
    type Err = DbError;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "warning" => Self::Warning,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return Err(DbError::Conflict(format!("unknown job state {s}"))),
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct JobRow {
    pub id: i64,
    pub kind: String,
    pub repository_id: Option<i64>,
    pub state: JobState,
    pub requested_by: String,
    pub params: Value,
    pub stats: Value,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

#[derive(FromRow)]
struct RawJob {
    id: i64,
    kind: String,
    repository_id: Option<i64>,
    state: String,
    requested_by: String,
    params: String,
    stats: String,
    error: Option<String>,
    created_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
}

impl TryFrom<RawJob> for JobRow {
    type Error = DbError;
    fn try_from(r: RawJob) -> Result<Self> {
        Ok(Self {
            id: r.id,
            kind: r.kind,
            repository_id: r.repository_id,
            state: r.state.parse()?,
            requested_by: r.requested_by,
            params: from_json("job.params", &r.params)?,
            stats: from_json("job.stats", &r.stats)?,
            error: r.error,
            created_at: r.created_at,
            started_at: r.started_at,
            finished_at: r.finished_at,
        })
    }
}

macro_rules! job_cols {
    () => {
        "id, kind, repository_id, state, requested_by, params, stats, error, created_at, started_at, finished_at"
    };
}

/// Filter for [`Db::jobs`].
#[derive(Debug, Default, Clone)]
pub struct JobFilter {
    pub repository_id: Option<i64>,
    pub state: Option<JobState>,
    /// Job kind (`sync`, `gc`, `verify`, ...).
    pub kind: Option<String>,
    pub limit: Option<i64>,
}

impl Db {
    pub async fn create_job(
        &self,
        kind: &str,
        repository_id: Option<i64>,
        requested_by: &str,
        params: &Value,
    ) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO job (kind, repository_id, state, requested_by, params, created_at)
             VALUES (?, ?, 'queued', ?, ?, ?) RETURNING id",
        )
        .bind(kind)
        .bind(repository_id)
        .bind(requested_by)
        .bind(to_json(params))
        .bind(now())
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    pub async fn job(&self, id: i64) -> Result<JobRow> {
        let r: Option<RawJob> = sqlx::query_as(concat!("SELECT ", job_cols!(), " FROM job WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        r.ok_or_else(|| DbError::NotFound(format!("job #{id}")))?.try_into()
    }

    pub async fn jobs(&self, f: &JobFilter) -> Result<Vec<JobRow>> {
        let mut qb = sqlx::QueryBuilder::new(concat!("SELECT ", job_cols!(), " FROM job WHERE 1 = 1"));
        if let Some(r) = f.repository_id {
            qb.push(" AND repository_id = ").push_bind(r);
        }
        if let Some(s) = f.state {
            qb.push(" AND state = ").push_bind(s.as_str());
        }
        if let Some(k) = &f.kind {
            qb.push(" AND kind = ").push_bind(k.clone());
        }
        qb.push(" ORDER BY id DESC LIMIT ").push_bind(f.limit.unwrap_or(100));
        let rows: Vec<RawJob> = qb.build_query_as().fetch_all(&self.pool).await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// Atomically moves a queued job to running. Fails if another job of the
    /// same repository is already running (one running job per repository).
    pub async fn start_job(&self, id: i64) -> Result<bool> {
        let r = sqlx::query(
            "UPDATE job SET state = 'running', started_at = ?
             WHERE id = ? AND state = 'queued' AND NOT EXISTS (
               SELECT 1 FROM job j2 WHERE j2.state = 'running' AND j2.repository_id IS NOT NULL
                 AND j2.repository_id = job.repository_id)",
        )
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    pub async fn finish_job(&self, id: i64, state: JobState, stats: &Value, error: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE job SET state = ?, stats = ?, error = ?, finished_at = ? WHERE id = ?")
            .bind(state.as_str())
            .bind(to_json(stats))
            .bind(error)
            .bind(now())
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Marks jobs left running by a crashed or killed process as failed.
    pub async fn fail_interrupted_jobs(&self) -> Result<u64> {
        let r = sqlx::query(
            "UPDATE job SET state = 'failed', error = 'interrupted (process stopped)', finished_at = ?
             WHERE state = 'running'",
        )
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }

    /// Deletes finished jobs older than `before`. Returns their ids (for log cleanup).
    pub async fn purge_jobs(&self, before: i64) -> Result<Vec<i64>> {
        let rows: Vec<(i64,)> =
            sqlx::query_as("DELETE FROM job WHERE finished_at IS NOT NULL AND finished_at < ? RETURNING id")
                .bind(before)
                .fetch_all(&self.pool)
                .await?;
        Ok(rows.into_iter().map(|r| r.0).collect())
    }
}

// ------------------------------------------------------------- audit log

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct AuditRow {
    pub id: i64,
    pub at: i64,
    pub actor: String,
    pub action: String,
    pub target: Option<String>,
    pub source: Option<String>,
    #[sqlx(json)]
    pub details: Value,
}

impl Db {
    pub async fn audit(
        &self,
        actor: &str,
        action: &str,
        target: Option<&str>,
        source: Option<&str>,
        details: &Value,
    ) -> Result<()> {
        sqlx::query("INSERT INTO audit_log (at, actor, action, target, source, details) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(now())
            .bind(actor)
            .bind(action)
            .bind(target)
            .bind(source)
            .bind(to_json(details))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn audit_entries(&self, limit: i64) -> Result<Vec<AuditRow>> {
        self.audit_search(limit, None, None).await
    }

    /// Newest first; `action` matches a prefix (`root.` or `auth.login`),
    /// `actor` exactly.
    pub async fn audit_search(&self, limit: i64, action: Option<&str>, actor: Option<&str>) -> Result<Vec<AuditRow>> {
        let prefix = action.map(|a| format!("{}%", a.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
        Ok(sqlx::query_as(
            "SELECT id, at, actor, action, target, source, details FROM audit_log
             WHERE (?1 IS NULL OR action LIKE ?1 ESCAPE '\\') AND (?2 IS NULL OR actor = ?2)
             ORDER BY id DESC LIMIT ?3",
        )
        .bind(prefix)
        .bind(actor)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Number and time of the newest audit entries with exactly this action
    /// since `since` (Unix seconds).
    pub async fn audit_count_since(&self, action: &str, since: i64) -> Result<(i64, Option<i64>)> {
        Ok(sqlx::query_as("SELECT COUNT(*), MAX(at) FROM audit_log WHERE action = ? AND at >= ?")
            .bind(action)
            .bind(since)
            .fetch_one(&self.pool)
            .await?)
    }

    /// Per remote: skip-list entries first seen since `since` (newly
    /// inaccessible packages).
    pub async fn new_skips_since(&self, since: i64) -> Result<Vec<(String, i64)>> {
        Ok(sqlx::query_as(
            "SELECT r.name, COUNT(*) FROM skip_entry s JOIN remote r ON r.id = s.remote_id
             WHERE s.first_seen >= ? GROUP BY r.name ORDER BY r.name",
        )
        .bind(since)
        .fetch_all(&self.pool)
        .await?)
    }
}

// ---------------------------------------------------------------- uploads

#[derive(Debug, Clone, Serialize, FromRow, PartialEq, Eq)]
pub struct UploadRow {
    pub path: String,
    pub sha256: String,
    pub size: i64,
    pub nevra: String,
    pub uploaded_at: i64,
    pub uploaded_by: String,
}

impl Db {
    /// Adds or replaces an uploaded package.
    pub async fn put_upload(&self, repository_id: i64, u: &UploadRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO upload (repository_id, path, sha256, size, nevra, uploaded_at, uploaded_by)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(repository_id, path) DO UPDATE SET sha256 = excluded.sha256, size = excluded.size,
               nevra = excluded.nevra, uploaded_at = excluded.uploaded_at, uploaded_by = excluded.uploaded_by",
        )
        .bind(repository_id)
        .bind(&u.path)
        .bind(&u.sha256)
        .bind(u.size)
        .bind(&u.nevra)
        .bind(u.uploaded_at)
        .bind(&u.uploaded_by)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn uploads(&self, repository_id: i64) -> Result<Vec<UploadRow>> {
        Ok(sqlx::query_as(
            "SELECT path, sha256, size, nevra, uploaded_at, uploaded_by FROM upload WHERE repository_id = ? ORDER BY path",
        )
        .bind(repository_id)
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn delete_upload(&self, repository_id: i64, path: &str) -> Result<()> {
        sqlx::query("DELETE FROM upload WHERE repository_id = ? AND path = ?")
            .bind(repository_id)
            .bind(path)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Cached parsed package header (zstd-compressed JSON).
    pub async fn package_meta(&self, sha256: &str) -> Result<Option<Vec<u8>>> {
        let r: Option<(Vec<u8>,)> = sqlx::query_as("SELECT meta FROM package_meta WHERE sha256 = ?")
            .bind(sha256)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.map(|r| r.0))
    }

    pub async fn put_package_meta(&self, sha256: &str, format: &str, meta: &[u8]) -> Result<()> {
        sqlx::query("INSERT OR REPLACE INTO package_meta (sha256, format, meta, created_at) VALUES (?, ?, ?, ?)")
            .bind(sha256)
            .bind(format)
            .bind(meta)
            .bind(now())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Drops cached headers of blobs that were removed from the pool.
    pub async fn prune_package_meta(&self, removed: &[String]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for sha in removed {
            sqlx::query("DELETE FROM package_meta WHERE sha256 = ?").bind(sha).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

// ----------------------------------------------------------- signing keys

#[derive(Debug, Clone, Serialize, FromRow)]
pub struct SigningKeyRow {
    pub id: i64,
    pub name: String,
    pub fingerprint: String,
    pub public_key: String,
    #[serde(skip)]
    pub secret_key: Option<String>,
    pub external_command: Option<String>,
    pub created_at: i64,
}

impl Db {
    pub async fn insert_signing_key(
        &self,
        name: &str,
        fingerprint: &str,
        public_key: &str,
        sealed_secret: Option<&str>,
        external_command: Option<&str>,
    ) -> Result<i64> {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO signing_key (name, fingerprint, public_key, secret_key, external_command, created_at)
             VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(name)
        .bind(fingerprint)
        .bind(public_key)
        .bind(sealed_secret)
        .bind(external_command)
        .bind(now())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| match e {
            sqlx::Error::Database(d) if d.is_unique_violation() => {
                DbError::Conflict(format!("signing key {name} already exists"))
            }
            e => e.into(),
        })?;
        Ok(id)
    }

    pub async fn signing_keys(&self) -> Result<Vec<SigningKeyRow>> {
        Ok(sqlx::query_as(
            "SELECT id, name, fingerprint, public_key, secret_key, external_command, created_at FROM signing_key ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    pub async fn signing_key(&self, name: &str) -> Result<SigningKeyRow> {
        sqlx::query_as(
            "SELECT id, name, fingerprint, public_key, secret_key, external_command, created_at FROM signing_key WHERE name = ?",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| DbError::NotFound(format!("signing key {name}")))
    }

    pub async fn delete_signing_key(&self, name: &str) -> Result<()> {
        sqlx::query("DELETE FROM signing_key WHERE name = ?").bind(name).execute(&self.pool).await?;
        Ok(())
    }
}

// -------------------------------------------------------- checksum aliases

impl Db {
    /// Records that the blob `sha256` has checksum `algo:value`.
    pub async fn add_checksum_aliases(&self, aliases: &[(String, String, String)]) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        for chunk in aliases.chunks(500) {
            let mut qb = sqlx::QueryBuilder::new("INSERT OR REPLACE INTO checksum_alias (algo, value, sha256) ");
            qb.push_values(chunk, |mut b, (algo, value, sha)| {
                b.push_bind(algo).push_bind(value).push_bind(sha);
            });
            qb.build().execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Looks up the blob for an upstream checksum.
    pub async fn checksum_alias(&self, algo: &str, value: &str) -> Result<Option<String>> {
        let r: Option<(String,)> = sqlx::query_as("SELECT sha256 FROM checksum_alias WHERE algo = ? AND value = ?")
            .bind(algo)
            .bind(value)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.map(|r| r.0))
    }

    /// Removes aliases pointing to blobs that no longer exist.
    pub async fn prune_checksum_aliases(&self, removed: &[String]) -> Result<()> {
        for chunk in removed.chunks(500) {
            let mut qb = sqlx::QueryBuilder::new("DELETE FROM checksum_alias WHERE sha256 IN (");
            let mut sep = qb.separated(", ");
            for s in chunk {
                sep.push_bind(s);
            }
            qb.push(")");
            qb.build().execute(&self.pool).await?;
        }
        Ok(())
    }
}

impl Db {
    /// Marks running jobs of a repository as failed (used when the caller
    /// holds the repository lock, so they cannot really be running).
    pub async fn fail_stale_jobs(&self, repository_id: i64) -> Result<u64> {
        let r = sqlx::query(
            "UPDATE job SET state = 'failed', error = 'interrupted (process stopped)', finished_at = ?
             WHERE state = 'running' AND repository_id = ?",
        )
        .bind(now())
        .bind(repository_id)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected())
    }
}

// -------------------------------------------------------------- scheduler

impl Db {
    pub async fn schedule_last_fired(&self, repository_id: i64) -> Result<Option<i64>> {
        let r: Option<(i64,)> = sqlx::query_as("SELECT last_fired FROM schedule_state WHERE repository_id = ?")
            .bind(repository_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.map(|r| r.0))
    }

    pub async fn set_schedule_last_fired(&self, repository_id: i64, at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO schedule_state (repository_id, last_fired) VALUES (?, ?)
             ON CONFLICT (repository_id) DO UPDATE SET last_fired = excluded.last_fired",
        )
        .bind(repository_id)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn system_schedule_last_fired(&self, name: &str) -> Result<Option<i64>> {
        let r: Option<(i64,)> = sqlx::query_as("SELECT last_fired FROM system_schedule WHERE name = ?")
            .bind(name)
            .fetch_optional(&self.pool)
            .await?;
        Ok(r.map(|r| r.0))
    }

    pub async fn set_system_schedule_last_fired(&self, name: &str, at: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO system_schedule (name, last_fired) VALUES (?, ?)
             ON CONFLICT (name) DO UPDATE SET last_fired = excluded.last_fired",
        )
        .bind(name)
        .bind(at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Queued jobs, oldest first.
    pub async fn queued_jobs(&self) -> Result<Vec<JobRow>> {
        let rows: Vec<RawJob> =
            sqlx::query_as(concat!("SELECT ", job_cols!(), " FROM job WHERE state = 'queued' ORDER BY id"))
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter().map(TryInto::try_into).collect()
    }

    /// Cancels a queued job. Returns false if it is no longer queued.
    pub async fn cancel_queued_job(&self, id: i64, reason: &str) -> Result<bool> {
        let r = sqlx::query(
            "UPDATE job SET state = 'cancelled', error = ?, finished_at = ? WHERE id = ? AND state = 'queued'",
        )
        .bind(reason)
        .bind(now())
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Job counts by state (metrics).
    pub async fn job_counts(&self) -> Result<Vec<(String, i64)>> {
        Ok(sqlx::query_as("SELECT state, COUNT(*) FROM job GROUP BY state").fetch_all(&self.pool).await?)
    }

    /// Per repository: time of the last successful sync job (metrics).
    pub async fn last_successful_syncs(&self) -> Result<Vec<(String, i64)>> {
        Ok(sqlx::query_as(
            "SELECT r.name, MAX(j.finished_at) FROM job j JOIN repository r ON r.id = j.repository_id
             WHERE j.kind = 'sync' AND j.state IN ('succeeded', 'warning') GROUP BY r.name",
        )
        .fetch_all(&self.pool)
        .await?)
    }

    /// Per repository: number of snapshots and creation time of the newest
    /// (metrics).
    pub async fn snapshot_stats(&self) -> Result<Vec<(String, i64, i64)>> {
        Ok(sqlx::query_as(
            "SELECT r.name, COUNT(s.id), COALESCE(MAX(s.created_at), 0) FROM repository r
             LEFT JOIN snapshot s ON s.repository_id = r.id GROUP BY r.name",
        )
        .fetch_all(&self.pool)
        .await?)
    }
}

// ---------------------------------------------------------- content users

impl Db {
    pub async fn set_content_user(&self, name: &str, password_hash: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO content_user (name, password_hash, created_at) VALUES (?, ?, ?)
             ON CONFLICT (name) DO UPDATE SET password_hash = excluded.password_hash",
        )
        .bind(name)
        .bind(password_hash)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn content_users(&self) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as("SELECT name, password_hash FROM content_user ORDER BY name").fetch_all(&self.pool).await?)
    }

    pub async fn delete_content_user(&self, name: &str) -> Result<()> {
        let r = sqlx::query("DELETE FROM content_user WHERE name = ?").bind(name).execute(&self.pool).await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!("content user {name}")));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn remote_repo_snapshot_publication_flow() {
        let db = Db::memory().await.unwrap();
        let rid = db.upsert_remote("r", "rpm", &json!({"url": "http://x"})).await.unwrap();
        assert_eq!(db.upsert_remote("r", "rpm", &json!({"url": "http://y"})).await.unwrap(), rid);
        assert_eq!(db.remote("r").await.unwrap().spec["url"], "http://y");

        let repo = db.upsert_repository("repo", "rpm", "mirror", &json!({})).await.unwrap();
        let entries: Vec<SnapshotEntry> = (0..2500)
            .map(|i| SnapshotEntry {
                path: format!("Packages/p{i}.rpm"),
                sha256: format!("{i:064x}"),
                size: 10,
                kind: "package".into(),
            })
            .collect();
        let s1 = db.create_snapshot(repo, None, Some("tok"), &json!({"n": 1}), &entries).await.unwrap();
        let snap = db.latest_snapshot(repo).await.unwrap().unwrap();
        assert_eq!((snap.id, snap.file_count, snap.total_size), (s1, 2500, 25000));
        assert_eq!(snap.summary["n"], 1);
        assert_eq!(db.snapshot_entries(s1).await.unwrap().len(), 2500);
        assert_eq!(db.referenced_blobs().await.unwrap().len(), 2500);

        let p = db.upsert_publication(repo, "el9/os", true).await.unwrap();
        db.set_publication_target(p, s1, "tree-1").await.unwrap();
        assert!(matches!(db.delete_snapshot(s1).await, Err(DbError::Conflict(_))));
        let other = db.upsert_repository("other", "rpm", "mirror", &json!({})).await.unwrap();
        assert!(db.upsert_publication(other, "el9/os", true).await.is_err());
        assert!(db.trees_in_use().await.unwrap().contains("tree-1"));
        db.delete_publication("el9/os").await.unwrap();
        db.delete_snapshot(s1).await.unwrap();
        assert!(db.referenced_blobs().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn one_running_job_per_repo() {
        let db = Db::memory().await.unwrap();
        let repo = db.upsert_repository("repo", "rpm", "mirror", &json!({})).await.unwrap();
        let a = db.create_job("sync", Some(repo), "cli", &json!({})).await.unwrap();
        let b = db.create_job("sync", Some(repo), "cli", &json!({})).await.unwrap();
        let g = db.create_job("gc", None, "cli", &json!({})).await.unwrap();
        assert!(db.start_job(a).await.unwrap());
        assert!(!db.start_job(b).await.unwrap());
        assert!(db.start_job(g).await.unwrap());
        db.finish_job(a, JobState::Succeeded, &json!({"files": 3}), None).await.unwrap();
        assert!(db.start_job(b).await.unwrap());
        assert_eq!(db.fail_interrupted_jobs().await.unwrap(), 2);
        let jobs = db.jobs(&JobFilter { repository_id: Some(repo), ..Default::default() }).await.unwrap();
        assert_eq!(jobs.len(), 2);
        assert_eq!(db.job(a).await.unwrap().stats["files"], 3);
        assert_eq!(db.job(b).await.unwrap().state, JobState::Failed);
    }

    #[tokio::test]
    async fn skips_and_audit() {
        let db = Db::memory().await.unwrap();
        let rid = db.upsert_remote("r", "rpm", &json!({})).await.unwrap();
        db.record_skip(rid, "Packages/a.rpm", "forbidden", Some(403)).await.unwrap();
        db.record_skip(rid, "Packages/a.rpm", "forbidden", Some(403)).await.unwrap();
        assert_eq!(db.skip_entries(rid).await.unwrap().len(), 1);
        assert_eq!(db.expire_skips(rid).await.unwrap(), 1);
        assert_eq!(db.skip_entries(rid).await.unwrap()[0].last_checked, 0);
        assert_eq!(db.new_skips_since(0).await.unwrap(), vec![("r".to_string(), 1)]);
        assert!(db.new_skips_since(now() + 10).await.unwrap().is_empty());
        db.clear_skip(rid, "Packages/a.rpm").await.unwrap();
        assert!(db.skip_entries(rid).await.unwrap().is_empty());

        db.audit("root", "login", None, Some("127.0.0.1"), &json!({"ok": true})).await.unwrap();
        assert_eq!(db.audit_entries(10).await.unwrap()[0].action, "login");
        db.audit("root", "root.login", None, None, &json!({})).await.unwrap();
        db.audit("alice", "root_login", None, None, &json!({})).await.unwrap();
        let (n, last) = db.audit_count_since("root.login", 0).await.unwrap();
        assert!(n == 1 && last.is_some());
        // `_` and `%` in the prefix are literal.
        let hits = db.audit_search(10, Some("root."), None).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(db.audit_search(10, Some("root_"), None).await.unwrap()[0].actor, "alice");
        assert_eq!(db.audit_search(10, None, Some("root")).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn file_database() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub/rr.db");
        {
            let db = Db::open(&p).await.unwrap();
            db.upsert_remote("r", "rpm", &json!({})).await.unwrap();
        }
        let db = Db::open(&p).await.unwrap();
        assert_eq!(db.remotes().await.unwrap().len(), 1);
    }
}
