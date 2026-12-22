//! Job queue, workers and scheduler of the Rustyrepo daemon.

pub mod cron;
pub mod monitor;
pub mod runner;
pub mod scheduler;

pub use runner::{JobRunner, JobSpec};
pub use scheduler::Scheduler;

#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error(transparent)]
    Db(#[from] rr_db::DbError),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T, E = JobError> = std::result::Result<T, E>;
