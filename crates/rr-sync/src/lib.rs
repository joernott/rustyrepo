//! The sync engine: applies configuration, synchronises repositories,
//! creates snapshots, publishes them and maintains the pool.

pub mod apply;
pub mod closure;
pub mod context;
pub mod deb;
pub mod diff;
pub mod fetch;
pub mod filters;
pub mod keys;
pub mod lock;
pub mod maint;
pub mod probe;
pub mod publish;
pub mod report;
pub mod rpm;
pub mod rpm_prune;
pub mod rpm_rebuild;
pub mod run;
pub mod uploads;

pub use context::Context;
pub use report::SyncReport;

use rr_fetch::FetchError;

#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error(transparent)]
    Db(#[from] rr_db::DbError),
    #[error(transparent)]
    Store(#[from] rr_store::StoreError),
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    Rpm(#[from] rr_rpm::RpmError),
    #[error(transparent)]
    Pgp(#[from] rr_pgp::PgpError),
    #[error(transparent)]
    Deb(#[from] rr_deb::DebError),
    #[error("invalid configuration: {0}")]
    Config(String),
    #[error("upstream: {0}")]
    Upstream(String),
    #[error("{0}")]
    Locked(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T, E = SyncError> = std::result::Result<T, E>;
