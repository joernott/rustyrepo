//! Process-level locks on the data directory.
//!
//! * Syncs and publishes hold a shared lock on `<data_dir>/.lock`; garbage
//!   collection holds it exclusively, so it never deletes blobs that a
//!   running sync has stored but not yet recorded in a snapshot.
//! * Each repository has its own exclusive lock, so the same repository is
//!   never synced twice at once (also across CLI and daemon).

use std::fs::{File, OpenOptions};
use std::path::Path;

use crate::{Result, SyncError};

pub struct Lock {
    _file: File,
}

fn open(path: &Path) -> Result<File> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| SyncError::Other(format!("{}: {e}", d.display())))?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| SyncError::Other(format!("{}: {e}", path.display())))
}

/// Shared lock on the data directory (waits).
pub fn data_shared(data_dir: &Path) -> Result<Lock> {
    let f = open(&data_dir.join(".lock"))?;
    f.lock_shared().map_err(|e| SyncError::Other(format!("lock: {e}")))?;
    Ok(Lock { _file: f })
}

/// Exclusive lock on the data directory (fails if anything else is running).
pub fn data_exclusive(data_dir: &Path) -> Result<Lock> {
    let f = open(&data_dir.join(".lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Lock { _file: f }),
        Err(_) => Err(SyncError::Locked("another sync or publish is running; try again later".into())),
    }
}

/// Exclusive lock for one repository (fails if it is already being synced).
pub fn repository(data_dir: &Path, repo: &str) -> Result<Lock> {
    let f = open(&data_dir.join("locks").join(format!("repo-{repo}.lock")))?;
    match f.try_lock() {
        Ok(()) => Ok(Lock { _file: f }),
        Err(_) => Err(SyncError::Locked(format!("repository {repo} is already being synced or published"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_vs_shared() {
        let d = tempfile::tempdir().unwrap();
        let a = repository(d.path(), "x").unwrap();
        assert!(repository(d.path(), "x").is_err());
        assert!(repository(d.path(), "y").is_ok());
        drop(a);
        assert!(repository(d.path(), "x").is_ok());

        let s = data_shared(d.path()).unwrap();
        let _s2 = data_shared(d.path()).unwrap();
        assert!(data_exclusive(d.path()).is_err());
        drop(s);
        drop(_s2);
        assert!(data_exclusive(d.path()).is_ok());
    }
}
