//! Upstream transports: HTTP(S), rsync and file://.
//!
//! All transports implement [`Transport`]. They fetch files relative to the
//! remote's base URL into a [`BlobStore`], verify them against the expected
//! size/checksum, and classify failures (concept §4.5):
//!
//! * [`Outcome::Inaccessible`]: the upstream refuses or lacks the file
//!   (401/403/404/410, rsync "No such file"/"Permission denied"). The sync
//!   decides whether to skip or fail.
//! * [`FetchError`]: transient errors that persisted after all retries,
//!   verification failures, local errors. Always fatal for the sync.

pub mod file;
pub mod http;
pub mod limit;
pub mod mirrorlist;
pub mod rsync;

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use rr_core::RelPath;
use rr_core::config::SyncConfig;
use rr_core::model::{Auth, RemoteSpec};
use rr_core::secrets::MasterKey;
use rr_store::{BlobInfo, BlobStore, Expect, StoreError};

#[derive(Debug, Clone)]
pub struct FileReq {
    pub path: RelPath,
    pub expect: Expect,
}

impl FileReq {
    pub fn new(path: RelPath, expect: Expect) -> Self {
        Self { path, expect }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Stored(BlobInfo),
    Inaccessible { status: Option<u16>, reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("{path}: {message}")]
    Transient { path: String, message: String },
    #[error("{path}: {source}")]
    Verification { path: String, source: StoreError },
    #[error("local storage: {0}")]
    Store(#[from] StoreError),
    #[error("configuration: {0}")]
    Config(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("cancelled")]
    Cancelled,
}

pub type FetchResult = Result<Outcome, FetchError>;

/// Download statistics shared between workers.
#[derive(Debug, Default)]
pub struct Progress {
    pub files_done: AtomicU64,
    pub files_failed: AtomicU64,
    pub bytes: AtomicU64,
    pub retries: AtomicU64,
}

impl Progress {
    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.files_done.load(Ordering::Relaxed),
            self.files_failed.load(Ordering::Relaxed),
            self.bytes.load(Ordering::Relaxed),
            self.retries.load(Ordering::Relaxed),
        )
    }
}

#[async_trait]
pub trait Transport: Send + Sync {
    /// Human-readable description (no secrets).
    fn describe(&self) -> String;

    /// Fetches one file.
    async fn fetch(&self, req: &FileReq, store: &dyn BlobStore, progress: &Progress) -> FetchResult;

    /// Fetches many files (concurrently where the transport supports it).
    async fn fetch_many(
        &self,
        reqs: Vec<FileReq>,
        store: Arc<dyn BlobStore>,
        progress: Arc<Progress>,
    ) -> Vec<(FileReq, FetchResult)>;

    /// Called after a successful sync with the paths that are still needed.
    /// rsync uses it to remove stale files from its staging directory.
    async fn cleanup(&self, _keep: &HashSet<RelPath>) -> Result<(), FetchError> {
        Ok(())
    }
}

/// Settings shared by all transports, derived from the remote spec and the
/// bootstrap configuration.
#[derive(Debug, Clone)]
pub struct TransportOptions {
    pub downloads: usize,
    pub retries: u32,
    pub timeout: Duration,
    pub bandwidth_limit: Option<u64>,
    pub user_agent: String,
    pub rsync_binary: std::path::PathBuf,
    /// Base delay for exponential backoff.
    pub backoff: Duration,
}

impl TransportOptions {
    pub fn from_spec(spec: &RemoteSpec, sync: &SyncConfig) -> Self {
        Self {
            downloads: spec.downloads.unwrap_or(sync.downloads_per_sync).max(1),
            retries: spec.retries.unwrap_or(4),
            timeout: spec
                .timeout
                .as_deref()
                .and_then(rr_core::time::parse_duration)
                .unwrap_or(Duration::from_secs(300)),
            bandwidth_limit: spec.bandwidth_limit.as_deref().and_then(rr_core::model::parse_bytes),
            user_agent: sync.user_agent.clone(),
            rsync_binary: sync.rsync_binary.clone(),
            backoff: Duration::from_secs(1),
        }
    }
}

/// Resolved credentials.
#[derive(Clone, Default)]
pub enum Credentials {
    #[default]
    None,
    Basic {
        username: String,
        password: String,
    },
    Bearer(String),
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Basic { username, .. } => write!(f, "Basic({username}, ***)"),
            Self::Bearer(_) => f.write_str("Bearer(***)"),
        }
    }
}

impl Credentials {
    pub fn resolve(auth: Option<&Auth>, key: Option<&MasterKey>) -> Result<Self, FetchError> {
        let read = |p: &std::path::Path| {
            let s = std::fs::read_to_string(p)
                .map(|s| s.trim_end_matches(['\r', '\n']).to_string())
                .map_err(|e| FetchError::Config(format!("cannot read {}: {e}", p.display())))?;
            if key.is_some_and(|k| k.is_key_text(&s)) {
                return Err(FetchError::Config(format!("{} is the master key, not a credential", p.display())));
            }
            Ok(s)
        };
        Ok(match auth {
            None => Self::None,
            Some(Auth::Basic { username, password, password_file }) => {
                let password = match (password, password_file) {
                    (Some(p), _) => p.reveal(key).map_err(|e| FetchError::Config(e.to_string()))?,
                    (None, Some(f)) => read(f)?,
                    (None, None) => return Err(FetchError::Config("basic auth without password".into())),
                };
                Self::Basic { username: username.clone(), password }
            }
            Some(Auth::Bearer { token, token_file }) => Self::Bearer(match (token, token_file) {
                (Some(t), _) => t.reveal(key).map_err(|e| FetchError::Config(e.to_string()))?,
                (None, Some(f)) => read(f)?,
                (None, None) => return Err(FetchError::Config("bearer auth without token".into())),
            }),
        })
    }
}

/// Builds the transport for a remote.
pub async fn build_transport(
    spec: &RemoteSpec,
    sync: &SyncConfig,
    staging_root: &std::path::Path,
    key: Option<&MasterKey>,
) -> Result<Arc<dyn Transport>, FetchError> {
    let opts = TransportOptions::from_spec(spec, sync);
    let creds = Credentials::resolve(spec.auth.as_ref(), key)?;
    let url = spec.url.as_str();
    if url.starts_with("http://") || url.starts_with("https://") {
        Ok(Arc::new(http::HttpTransport::new(spec, opts, creds).await?))
    } else if url.starts_with("rsync://") || url.starts_with("ssh://") {
        let staging = staging_root.join(&spec.name);
        Ok(Arc::new(rsync::RsyncTransport::new(spec, opts, creds, staging)?))
    } else if let Some(path) = url.strip_prefix("file://") {
        Ok(Arc::new(file::FileTransport::new(std::path::Path::new(path), opts)))
    } else {
        Err(FetchError::Config(format!("unsupported URL {url}")))
    }
}

/// Exponential backoff for attempt `n` (0-based), capped at 60 s.
pub(crate) fn backoff(base: Duration, attempt: u32) -> Duration {
    base.saturating_mul(1u32 << attempt.min(6)).min(Duration::from_secs(60))
}

/// Strips credentials from a URL for logging.
pub fn redact_url(u: &str) -> String {
    match url::Url::parse(u) {
        Ok(mut p) => {
            if p.password().is_some() {
                let _ = p.set_password(Some("***"));
            }
            p.to_string()
        }
        Err(_) => u.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_key_is_no_credential() {
        let d = tempfile::tempdir().unwrap();
        let key_path = d.path().join("master.key");
        let key = MasterKey::load_or_create(&key_path).unwrap();
        let other = d.path().join("password");
        std::fs::write(&other, "s3cret\n").unwrap();
        let basic = |f: &std::path::Path| rr_core::model::Auth::Basic {
            username: "u".into(),
            password: None,
            password_file: Some(f.to_path_buf()),
        };
        let ok = Credentials::resolve(Some(&basic(&other)), Some(&key)).unwrap();
        assert!(matches!(ok, Credentials::Basic { ref password, .. } if password == "s3cret"));
        let e = Credentials::resolve(Some(&basic(&key_path)), Some(&key)).err().unwrap();
        assert!(e.to_string().contains("master key"), "{e}");
        let bearer = rr_core::model::Auth::Bearer { token: None, token_file: Some(key_path) };
        assert!(Credentials::resolve(Some(&bearer), Some(&key)).is_err());
    }
}
