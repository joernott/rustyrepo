//! Bootstrap configuration (`/etc/rustyrepo/rustyrepo.toml`).
//!
//! Only settings needed to start the process live here. Remotes,
//! repositories and publications are stored in the database.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/rustyrepo/rustyrepo.toml";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// Root of all state: pool, trees, public, logs, staging.
    pub data_dir: PathBuf,
    /// SQLite database file. Defaults to `<data_dir>/rustyrepo.db`.
    pub database: Option<PathBuf>,
    /// File holding the master key that encrypts secrets at rest.
    pub master_key: PathBuf,
    pub log: LogConfig,
    pub content: ListenerConfig,
    pub admin: ListenerConfig,
    pub sync: SyncConfig,
    pub scheduler: SchedulerConfig,
    /// Sessions, break-glass `root`, LDAP and OIDC.
    pub auth: crate::auth_config::AuthConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("/var/lib/rustyrepo"),
            database: None,
            master_key: PathBuf::from("/etc/rustyrepo/master.key"),
            log: LogConfig::default(),
            content: ListenerConfig { listen: "0.0.0.0:8080".parse().unwrap(), tls: None, directory_listing: false },
            admin: ListenerConfig { listen: "127.0.0.1:8081".parse().unwrap(), tls: None, directory_listing: false },
            sync: SyncConfig::default(),
            scheduler: SchedulerConfig::default(),
            auth: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogConfig {
    pub format: LogFormat,
    /// `tracing` filter directive, e.g. `info` or `rustyrepo=debug,info`.
    pub level: String,
    /// Days to keep per-job log files.
    pub job_log_retention_days: u32,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self { format: LogFormat::Text, level: "info".into(), job_log_retention_days: 90 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    Text,
    Json,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListenerConfig {
    pub listen: SocketAddr,
    pub tls: Option<TlsConfig>,
    /// Content listener: HTML listings for directories.
    #[serde(default)]
    pub directory_listing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub cert: PathBuf,
    pub key: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SyncConfig {
    /// Maximum number of jobs running at the same time.
    pub max_parallel_jobs: usize,
    /// Default number of concurrent downloads per sync.
    pub downloads_per_sync: usize,
    /// Path of the rsync binary.
    pub rsync_binary: PathBuf,
    /// HTTP user agent.
    pub user_agent: String,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            max_parallel_jobs: 2,
            downloads_per_sync: 8,
            rsync_binary: PathBuf::from("rsync"),
            user_agent: format!("rustyrepo/{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// What the scheduler does when a run was missed (daemon not running at the
/// scheduled time).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MissedRuns {
    /// Run once as soon as possible.
    #[default]
    RunOnce,
    /// Wait for the next scheduled time.
    Skip,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SchedulerConfig {
    pub missed_runs: MissedRuns,
    /// Spread scheduled syncs: each repository is delayed by a stable
    /// offset between 0 and this duration (e.g. `10m`).
    pub jitter: String,
    /// Cron expression for garbage collection and job log retention
    /// (empty: disabled).
    pub maintenance: String,
    /// Cron expression for re-hashing the whole pool and checking that every
    /// referenced blob exists (empty: disabled). Reads every byte, so keep
    /// it infrequent.
    pub verify: String,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            missed_runs: MissedRuns::RunOnce,
            jitter: "0s".into(),
            maintenance: "30 3 * * *".into(),
            verify: "0 4 * * 0".into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read { path: PathBuf, source: std::io::Error },
    #[error("invalid configuration in {path}: {source}")]
    Parse { path: PathBuf, source: toml::de::Error },
    #[error("invalid configuration in {path}: {msg}")]
    Invalid { path: PathBuf, msg: String },
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read { path: path.into(), source })?;
        let c = Self::parse(&text).map_err(|source| ConfigError::Parse { path: path.into(), source })?;
        c.validate().map_err(|msg| ConfigError::Invalid { path: path.into(), msg })?;
        Ok(c)
    }

    /// Checks values serde cannot (durations, networks, combinations).
    pub fn validate(&self) -> Result<(), String> {
        crate::time::parse_duration(&self.scheduler.jitter)
            .ok_or_else(|| format!("scheduler: invalid jitter {:?}", self.scheduler.jitter))?;
        self.auth.validate()
    }

    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn database_path(&self) -> PathBuf {
        self.database.clone().unwrap_or_else(|| self.data_dir.join("rustyrepo.db"))
    }

    pub fn paths(&self) -> DataPaths {
        DataPaths::new(&self.data_dir)
    }
}

/// Well-known directories below `data_dir`. All of them must be on the same
/// file system, because blobs are hardlinked between them.
#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
    pub pool: PathBuf,
    pub tmp: PathBuf,
    pub trees: PathBuf,
    pub public: PathBuf,
    pub staging: PathBuf,
    pub job_logs: PathBuf,
}

impl DataPaths {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            pool: root.join("pool"),
            tmp: root.join("tmp"),
            trees: root.join("trees"),
            public: root.join("public"),
            staging: root.join("staging"),
            job_logs: root.join("logs").join("jobs"),
        }
    }

    pub fn create_all(&self) -> std::io::Result<()> {
        for d in [&self.pool, &self.tmp, &self.trees, &self.public, &self.staging, &self.job_logs] {
            std::fs::create_dir_all(d)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_override() {
        let c = Config::parse("data_dir = \"/srv/rr\"\n[admin]\nlisten = \"0.0.0.0:9000\"\n").unwrap();
        assert_eq!(c.database_path(), PathBuf::from("/srv/rr/rustyrepo.db"));
        assert_eq!(c.admin.listen.port(), 9000);
        assert_eq!(c.content.listen.port(), 8080);
        assert_eq!(c.log.format, LogFormat::Text);
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(Config::parse("data_dirr = \"/x\"").is_err());
    }
}
