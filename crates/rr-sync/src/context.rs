use std::sync::{Arc, RwLock};

use rr_core::config::{Config, DataPaths};
use rr_core::model::{Format, RemoteSpec, RepositorySpec};
use rr_core::secrets::MasterKey;
use rr_db::{Db, RemoteRow, RepositoryRow};
use rr_store::{BlobStore, LocalStore};

use crate::{Result, SyncError};

/// Everything a sync, publish or maintenance operation needs.
#[derive(Clone)]
pub struct Context {
    /// Replaced as a whole when the daemon reloads its configuration.
    config: Arc<RwLock<Arc<Config>>>,
    pub paths: DataPaths,
    pub db: Db,
    pub store: Arc<LocalStore>,
    pub master_key: Option<MasterKey>,
}

impl Context {
    pub async fn open(config: Config) -> Result<Self> {
        let paths = config.paths();
        paths.create_all().map_err(|e| SyncError::Other(format!("{}: {e}", paths.root.display())))?;
        let db = Db::open(&config.database_path()).await?;
        let store = Arc::new(LocalStore::new(&paths.pool, &paths.tmp)?);
        let master_key = if config.master_key.exists() {
            Some(MasterKey::load(&config.master_key).map_err(|e| SyncError::Config(e.to_string()))?)
        } else {
            None
        };
        Ok(Self { config: Arc::new(RwLock::new(Arc::new(config))), paths, db, store, master_key })
    }

    /// The current configuration.
    pub fn config(&self) -> Arc<Config> {
        self.config.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Replaces the configuration (reload). `data_dir`, the database and the
    /// master key of the running process do not change.
    pub fn set_config(&self, config: Config) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(config);
    }

    pub fn blob_store(&self) -> Arc<dyn BlobStore> {
        self.store.clone()
    }

    pub fn require_master_key(&self) -> Result<&MasterKey> {
        self.master_key.as_ref().ok_or_else(|| {
            SyncError::Config(format!(
                "master key {} not found; run `rustyrepo init`",
                self.config().master_key.display()
            ))
        })
    }

    /// The signer for a stored signing key.
    pub async fn signer(&self, name: &str) -> Result<(rr_pgp::Signer, rr_db::SigningKeyRow)> {
        let row = self.db.signing_key(name).await?;
        let signer = match (&row.secret_key, &row.external_command) {
            (Some(sealed), _) => {
                let armored = self
                    .require_master_key()?
                    .open_string(sealed)
                    .map_err(|e| SyncError::Config(format!("signing key {name}: {e}")))?;
                rr_pgp::Signer::from_secret_armored(&armored)?
            }
            (None, Some(cmd)) => rr_pgp::Signer::External(cmd.clone()),
            (None, None) => return Err(SyncError::Config(format!("signing key {name} has no secret and no command"))),
        };
        Ok((signer, row))
    }

    pub async fn remote_spec(&self, name: &str) -> Result<(RemoteRow, RemoteSpec)> {
        let row = self.db.remote(name).await?;
        let spec: RemoteSpec = serde_json::from_value(row.spec.clone())
            .map_err(|e| SyncError::Config(format!("remote {name}: stored spec invalid: {e}")))?;
        Ok((row, spec))
    }

    pub async fn repository_spec(&self, name: &str) -> Result<(RepositoryRow, RepositorySpec)> {
        let row = self.db.repository(name).await?;
        let spec = repo_spec(&row)?;
        Ok((row, spec))
    }
}

pub fn repo_spec(row: &RepositoryRow) -> Result<RepositorySpec> {
    serde_json::from_value(row.spec.clone())
        .map_err(|e| SyncError::Config(format!("repository {}: stored spec invalid: {e}", row.name)))
}

pub fn format_of(row: &RepositoryRow) -> Result<Format> {
    row.format.parse().map_err(SyncError::Config)
}
