//! Garbage collection of unreferenced blobs.

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use crate::{BlobStore, Result};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub blobs_total: u64,
    pub blobs_removed: u64,
    pub bytes_removed: u64,
    /// Unreferenced but younger than the grace period (possibly in use by a running sync).
    pub blobs_too_young: u64,
}

/// Deletes blobs not in `referenced` that are older than `grace`.
/// With `dry_run`, only reports what would be deleted.
pub async fn collect(
    store: &dyn BlobStore,
    referenced: &HashSet<String>,
    grace: Duration,
    dry_run: bool,
) -> Result<GcReport> {
    let cutoff = SystemTime::now().checked_sub(grace).unwrap_or(SystemTime::UNIX_EPOCH);
    let mut report = GcReport::default();
    for blob in store.list().await? {
        report.blobs_total += 1;
        if referenced.contains(&blob.sha256) {
            continue;
        }
        if blob.modified > cutoff {
            report.blobs_too_young += 1;
            continue;
        }
        if !dry_run {
            store.delete(&blob.sha256).await?;
        }
        report.blobs_removed += 1;
        report.bytes_removed += blob.size;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Expect, LocalStore};

    #[tokio::test]
    async fn removes_only_unreferenced_old_blobs() {
        let d = tempfile::tempdir().unwrap();
        let s = LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap();
        let keep = s.put_bytes(b"keep", &Expect::none()).await.unwrap();
        let drop = s.put_bytes(b"drop", &Expect::none()).await.unwrap();
        let refs: HashSet<String> = [keep.sha256.clone()].into();

        let r = collect(&s, &refs, Duration::from_secs(3600), false).await.unwrap();
        assert_eq!(r.blobs_too_young, 1);
        assert_eq!(r.blobs_removed, 0);

        let r = collect(&s, &refs, Duration::ZERO, true).await.unwrap();
        assert_eq!(r.blobs_removed, 1);
        assert!(s.exists(&drop.sha256).await.unwrap(), "dry run must not delete");

        let r = collect(&s, &refs, Duration::ZERO, false).await.unwrap();
        assert_eq!((r.blobs_removed, r.bytes_removed), (1, 4));
        assert!(!s.exists(&drop.sha256).await.unwrap());
        assert!(s.exists(&keep.sha256).await.unwrap());
    }

    /// Hardlinked files (import --link, rsync staging) keep their old mtime;
    /// they must still get the grace period.
    #[tokio::test]
    async fn hardlinked_old_files_are_young() {
        let d = tempfile::tempdir().unwrap();
        let s = LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap();
        let old = d.path().join("old.rpm");
        std::fs::write(&old, b"imported long ago").unwrap();
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000)).unwrap();
        drop(f);
        let b = s.ingest_file(&old, &Expect::none(), crate::IngestMode::Hardlink).await.unwrap();
        let r = collect(&s, &HashSet::new(), Duration::from_secs(3600), false).await.unwrap();
        assert_eq!((r.blobs_removed, r.blobs_too_young), (0, 1));
        assert!(s.exists(&b.sha256).await.unwrap());
    }
}
