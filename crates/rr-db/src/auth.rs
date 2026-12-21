//! Authentication tables: API tokens, sessions and local accounts.

use serde::Serialize;
use sqlx::FromRow;

use crate::{Db, DbError, Result, from_json, to_json};

fn now() -> i64 {
    rr_core::time::now()
}

// ------------------------------------------------------------- API tokens

/// An API token (never the token itself; only its hash is stored).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ApiTokenRow {
    pub id: i64,
    pub name: String,
    /// `service` or `personal`.
    pub kind: String,
    /// Personal tokens: the user (`ldap:alice`); service tokens: empty.
    pub owner: String,
    pub role: String,
    /// Repositories the token is limited to (`None`: all).
    pub repositories: Option<Vec<String>>,
    pub created_at: i64,
    pub created_by: String,
    pub last_used: Option<i64>,
    pub expires_at: Option<i64>,
}

#[derive(FromRow)]
struct RawToken {
    id: i64,
    name: String,
    kind: String,
    owner: String,
    role: String,
    repositories: Option<String>,
    created_at: i64,
    created_by: String,
    last_used: Option<i64>,
    expires_at: Option<i64>,
}

impl TryFrom<RawToken> for ApiTokenRow {
    type Error = DbError;
    fn try_from(r: RawToken) -> Result<Self> {
        Ok(Self {
            id: r.id,
            name: r.name,
            kind: r.kind,
            owner: r.owner,
            role: r.role,
            repositories: r.repositories.as_deref().map(|s| from_json("api_token.repositories", s)).transpose()?,
            created_at: r.created_at,
            created_by: r.created_by,
            last_used: r.last_used,
            expires_at: r.expires_at,
        })
    }
}

macro_rules! token_cols {
    () => {
        "id, name, kind, owner, role, repositories, created_at, created_by, last_used, expires_at"
    };
}

/// A token to store.
#[derive(Debug, Clone)]
pub struct NewApiToken<'a> {
    pub name: &'a str,
    pub token_hash: &'a str,
    pub kind: &'a str,
    pub owner: &'a str,
    pub role: &'a str,
    pub repositories: Option<&'a [String]>,
    pub expires_at: Option<i64>,
    pub created_by: &'a str,
}

impl Db {
    pub async fn create_api_token(&self, t: &NewApiToken<'_>) -> Result<i64> {
        let r: std::result::Result<(i64,), _> = sqlx::query_as(
            "INSERT INTO api_token (name, token_hash, kind, owner, role, repositories, expires_at, created_at, created_by)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(t.name)
        .bind(t.token_hash)
        .bind(t.kind)
        .bind(t.owner)
        .bind(t.role)
        .bind(t.repositories.map(|r| to_json(&r)))
        .bind(t.expires_at)
        .bind(now())
        .bind(t.created_by)
        .fetch_one(&self.pool)
        .await;
        match r {
            Ok((id,)) => Ok(id),
            Err(sqlx::Error::Database(d)) if d.is_unique_violation() => {
                Err(DbError::Conflict(format!("API token {} already exists", t.name)))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Tokens of one owner (`Some("")`: service tokens), or all.
    pub async fn api_tokens(&self, owner: Option<&str>) -> Result<Vec<ApiTokenRow>> {
        let rows: Vec<RawToken> = match owner {
            Some(o) => {
                sqlx::query_as(concat!(
                    "SELECT ",
                    token_cols!(),
                    " FROM api_token WHERE owner = ? ORDER BY owner, name"
                ))
                .bind(o)
                .fetch_all(&self.pool)
                .await?
            }
            None => {
                sqlx::query_as(concat!("SELECT ", token_cols!(), " FROM api_token ORDER BY owner, name"))
                    .fetch_all(&self.pool)
                    .await?
            }
        };
        rows.into_iter().map(TryInto::try_into).collect()
    }

    pub async fn api_token(&self, id: i64) -> Result<ApiTokenRow> {
        let r: Option<RawToken> = sqlx::query_as(concat!("SELECT ", token_cols!(), " FROM api_token WHERE id = ?"))
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        r.ok_or_else(|| DbError::NotFound(format!("API token #{id}")))?.try_into()
    }

    /// Looks up an unexpired token by hash and records its use.
    pub async fn use_api_token(&self, token_hash: &str) -> Result<Option<ApiTokenRow>> {
        let t = now();
        let r: Option<RawToken> = sqlx::query_as(concat!(
            "UPDATE api_token SET last_used = ? WHERE token_hash = ? AND (expires_at IS NULL OR expires_at > ?)
             RETURNING ",
            token_cols!(),
            ""
        ))
        .bind(t)
        .bind(token_hash)
        .bind(t)
        .fetch_optional(&self.pool)
        .await?;
        r.map(TryInto::try_into).transpose()
    }

    pub async fn delete_api_token(&self, id: i64) -> Result<()> {
        let r = sqlx::query("DELETE FROM api_token WHERE id = ?").bind(id).execute(&self.pool).await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!("API token #{id}")));
        }
        Ok(())
    }

    /// Deletes a token by owner and name (`owner` "" for service tokens).
    pub async fn delete_api_token_named(&self, owner: &str, name: &str) -> Result<()> {
        let r = sqlx::query("DELETE FROM api_token WHERE owner = ? AND name = ?")
            .bind(owner)
            .bind(name)
            .execute(&self.pool)
            .await?;
        if r.rows_affected() == 0 {
            return Err(DbError::NotFound(format!("API token {name}")));
        }
        Ok(())
    }

    /// Revokes all personal tokens of a user. Returns how many.
    pub async fn delete_api_tokens_of(&self, owner: &str) -> Result<u64> {
        if owner.is_empty() {
            return Ok(0);
        }
        Ok(sqlx::query("DELETE FROM api_token WHERE owner = ?").bind(owner).execute(&self.pool).await?.rows_affected())
    }

    /// Removes tokens that expired more than `grace` seconds ago.
    pub async fn purge_expired_tokens(&self, grace: i64) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM api_token WHERE expires_at IS NOT NULL AND expires_at < ?")
            .bind(now() - grace)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }
}

// --------------------------------------------------------------- sessions

#[derive(Debug, Clone, Serialize, FromRow, PartialEq, Eq)]
pub struct SessionRow {
    #[serde(skip)]
    pub id_hash: String,
    pub principal: String,
    pub role: String,
    #[serde(skip)]
    pub csrf: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_seen: i64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    #[serde(skip)]
    pub id_token: Option<String>,
}

macro_rules! session_cols {
    () => {
        "id_hash, principal, role, csrf, created_at, expires_at, last_seen, ip, user_agent, id_token"
    };
}

impl Db {
    pub async fn create_session(&self, s: &SessionRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO session (id_hash, principal, role, csrf, created_at, expires_at, last_seen, ip, user_agent, id_token)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&s.id_hash)
        .bind(&s.principal)
        .bind(&s.role)
        .bind(&s.csrf)
        .bind(s.created_at)
        .bind(s.expires_at)
        .bind(s.last_seen)
        .bind(&s.ip)
        .bind(&s.user_agent)
        .bind(&s.id_token)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// A live session: not past its absolute end and seen within `idle`
    /// seconds. Updates `last_seen`.
    pub async fn touch_session(&self, id_hash: &str, idle: i64) -> Result<Option<SessionRow>> {
        let t = now();
        Ok(sqlx::query_as(concat!(
            "UPDATE session SET last_seen = ? WHERE id_hash = ? AND expires_at > ? AND last_seen > ?
             RETURNING ",
            session_cols!(),
            ""
        ))
        .bind(t)
        .bind(id_hash)
        .bind(t)
        .bind(t - idle)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Ends a session; returns it if it existed.
    pub async fn delete_session(&self, id_hash: &str) -> Result<Option<SessionRow>> {
        Ok(sqlx::query_as(concat!("DELETE FROM session WHERE id_hash = ? RETURNING ", session_cols!(), ""))
            .bind(id_hash)
            .fetch_optional(&self.pool)
            .await?)
    }

    /// Ends all sessions of a principal. Returns how many.
    pub async fn delete_sessions_of(&self, principal: &str) -> Result<u64> {
        Ok(sqlx::query("DELETE FROM session WHERE principal = ?")
            .bind(principal)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    pub async fn sessions(&self) -> Result<Vec<SessionRow>> {
        Ok(sqlx::query_as(concat!("SELECT ", session_cols!(), " FROM session ORDER BY created_at DESC"))
            .fetch_all(&self.pool)
            .await?)
    }

    /// Removes sessions past their end or idle longer than `idle` seconds.
    pub async fn purge_sessions(&self, idle: i64) -> Result<u64> {
        let t = now();
        Ok(sqlx::query("DELETE FROM session WHERE expires_at <= ? OR last_seen <= ?")
            .bind(t)
            .bind(t - idle)
            .execute(&self.pool)
            .await?
            .rows_affected())
    }
}

// --------------------------------------------------------- local accounts

impl Db {
    pub async fn set_local_password(&self, name: &str, password_hash: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO local_account (name, password_hash, updated_at) VALUES (?, ?, ?)
             ON CONFLICT (name) DO UPDATE SET password_hash = excluded.password_hash, updated_at = excluded.updated_at",
        )
        .bind(name)
        .bind(password_hash)
        .bind(now())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn local_password(&self, name: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT password_hash FROM local_account WHERE name = ?")
            .bind(name)
            .fetch_optional(&self.pool)
            .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("t.db")).await.unwrap();
        (dir, db)
    }

    fn token<'a>(name: &'a str, hash: &'a str, owner: &'a str) -> NewApiToken<'a> {
        NewApiToken {
            name,
            token_hash: hash,
            kind: if owner.is_empty() { "service" } else { "personal" },
            owner,
            role: "viewer",
            repositories: None,
            expires_at: None,
            created_by: "test",
        }
    }

    #[tokio::test]
    async fn tokens() {
        let (_d, db) = db().await;
        let repos = vec!["el9".to_string()];
        let id = db
            .create_api_token(&NewApiToken { repositories: Some(&repos), role: "operator", ..token("ci", "h1", "") })
            .await
            .unwrap();
        // Same name for another owner is fine, twice for one owner is not.
        db.create_api_token(&token("ci", "h2", "ldap:alice")).await.unwrap();
        assert!(matches!(db.create_api_token(&token("ci", "h3", "ldap:alice")).await, Err(DbError::Conflict(_))));

        let t = db.use_api_token("h1").await.unwrap().unwrap();
        assert_eq!((t.id, t.role.as_str(), t.repositories.as_deref()), (id, "operator", Some(&repos[..])));
        assert!(t.last_used.is_some());
        assert_eq!(db.api_tokens(Some("")).await.unwrap().len(), 1);
        assert_eq!(db.api_tokens(None).await.unwrap().len(), 2);

        // Expired tokens do not authenticate.
        db.create_api_token(&NewApiToken { expires_at: Some(now() - 1), ..token("old", "h4", "ldap:bob") })
            .await
            .unwrap();
        assert!(db.use_api_token("h4").await.unwrap().is_none());
        assert_eq!(db.purge_expired_tokens(0).await.unwrap(), 1);

        assert_eq!(db.delete_api_tokens_of("ldap:alice").await.unwrap(), 1);
        db.delete_api_token_named("", "ci").await.unwrap();
        assert!(db.api_tokens(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn sessions_and_local_accounts() {
        let (_d, db) = db().await;
        let t = now();
        let s = SessionRow {
            id_hash: "s1".into(),
            principal: "root".into(),
            role: "admin".into(),
            csrf: "c".into(),
            created_at: t,
            expires_at: t + 100,
            last_seen: t,
            ip: Some("127.0.0.1".into()),
            user_agent: None,
            id_token: None,
        };
        db.create_session(&s).await.unwrap();
        assert_eq!(db.touch_session("s1", 60).await.unwrap().unwrap().principal, "root");
        assert!(db.touch_session("nope", 60).await.unwrap().is_none());
        // Idle too long.
        sqlx::query("UPDATE session SET last_seen = ?").bind(t - 120).execute(&db.pool).await.unwrap();
        assert!(db.touch_session("s1", 60).await.unwrap().is_none());
        assert_eq!(db.purge_sessions(60).await.unwrap(), 1);

        db.create_session(&SessionRow { id_hash: "s2".into(), ..s.clone() }).await.unwrap();
        assert_eq!(db.delete_sessions_of("root").await.unwrap(), 1);

        assert!(db.local_password("root").await.unwrap().is_none());
        db.set_local_password("root", "$argon2id$x").await.unwrap();
        db.set_local_password("root", "$argon2id$y").await.unwrap();
        assert_eq!(db.local_password("root").await.unwrap().as_deref(), Some("$argon2id$y"));
    }
}
