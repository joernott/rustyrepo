//! Maintenance: snapshot retention, garbage collection, pool verification
//! and importing existing trees.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, SystemTime};

use rr_core::model::RepositorySpec;
use rr_core::{ChecksumAlgo, Hasher};
use rr_store::gc::GcReport;
use rr_store::{BlobStore, Expect, IngestMode};
use serde::Serialize;
use tracing::{info, warn};

use crate::{Context, Result, SyncError, lock};

/// Default number of snapshots kept per repository.
pub const DEFAULT_KEEP: u32 = 10;

/// Deletes the oldest snapshots beyond the retention limit. Published
/// snapshots are always kept. Returns the deleted ids.
pub async fn apply_retention(ctx: &Context, repository_id: i64, spec: &RepositorySpec) -> Result<Vec<i64>> {
    let keep = spec.retention.snapshots.unwrap_or(DEFAULT_KEEP).max(1) as usize;
    let published: HashSet<i64> =
        ctx.db.publications(Some(repository_id)).await?.iter().filter_map(|p| p.snapshot_id).collect();
    let mut deleted = Vec::new();
    for s in ctx.db.snapshots(repository_id).await?.into_iter().skip(keep) {
        if published.contains(&s.id) {
            continue;
        }
        ctx.db.delete_snapshot(s.id).await?;
        deleted.push(s.id);
    }
    if !deleted.is_empty() {
        info!("retention: deleted snapshots {deleted:?}");
    }
    Ok(deleted)
}

#[derive(Debug, Default, Serialize)]
pub struct MaintenanceReport {
    pub trees_removed: u64,
    pub blobs: GcReportSer,
    pub tmp_files_removed: u64,
    pub jobs_purged: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct GcReportSer {
    pub total: u64,
    pub removed: u64,
    pub bytes_removed: u64,
    pub too_young: u64,
}

impl From<GcReport> for GcReportSer {
    fn from(r: GcReport) -> Self {
        Self {
            total: r.blobs_total,
            removed: r.blobs_removed,
            bytes_removed: r.bytes_removed,
            too_young: r.blobs_too_young,
        }
    }
}

fn older_than(path: &Path, grace: Duration) -> bool {
    std::fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .map(|m| SystemTime::now().duration_since(m).unwrap_or_default() >= grace)
        .unwrap_or(false)
}

/// Garbage collection: unused publication trees, unreferenced blobs, stale
/// temp files, old jobs and their logs. Needs exclusive access.
/// A dry run changes nothing and takes no lock, so its numbers may be
/// slightly off while a sync is running.
pub async fn gc(ctx: &Context, grace: Duration, dry_run: bool) -> Result<MaintenanceReport> {
    let _lock = if dry_run { None } else { Some(lock::data_exclusive(&ctx.paths.root)?) };
    let mut report = MaintenanceReport::default();

    // Trees no publication points to (kept for `grace` for clients still reading them).
    let in_use = ctx.db.trees_in_use().await?;
    if let Ok(rd) = std::fs::read_dir(&ctx.paths.trees) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if in_use.contains(&name) || !older_than(&e.path(), grace) {
                continue;
            }
            if !dry_run {
                rr_store::tree::remove_tree(&e.path()).await?;
            }
            report.trees_removed += 1;
        }
    }

    // Blobs. Must come after tree removal only in the sense that trees hold
    // hardlinks; the pool decides on database references alone.
    let referenced = ctx.db.referenced_blobs().await?;
    let before: HashSet<String> =
        if dry_run { HashSet::new() } else { ctx.store.list().await?.into_iter().map(|b| b.sha256).collect() };
    let r = rr_store::gc::collect(ctx.store.as_ref(), &referenced, grace, dry_run).await?;
    if !dry_run && r.blobs_removed > 0 {
        let after: HashSet<String> = ctx.store.list().await?.into_iter().map(|b| b.sha256).collect();
        let removed: Vec<String> = before.difference(&after).cloned().collect();
        ctx.db.prune_checksum_aliases(&removed).await?;
        ctx.db.prune_package_meta(&removed).await?;
    }
    report.blobs = r.into();

    // Stale temp files (interrupted downloads older than a week).
    for dir in [ctx.paths.tmp.clone(), ctx.paths.tmp.join("partial")] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                if e.file_type().map(|t| t.is_file()).unwrap_or(false)
                    && older_than(&e.path(), Duration::from_secs(7 * 86_400))
                {
                    if !dry_run {
                        let _ = std::fs::remove_file(e.path());
                    }
                    report.tmp_files_removed += 1;
                }
            }
        }
    }

    // Jobs and job logs.
    let days = i64::from(ctx.config().log.job_log_retention_days);
    if !dry_run && days > 0 {
        let ids = ctx.db.purge_jobs(rr_core::time::now() - days * 86_400).await?;
        for id in &ids {
            let _ = std::fs::remove_file(ctx.paths.job_logs.join(format!("{id}.log")));
        }
        report.jobs_purged = ids.len() as u64;
        // Acknowledged entries of "needs attention" refer to such jobs and
        // to past days; their keys don't come back.
        ctx.db.purge_attention_acks(rr_core::time::now() - days.max(30) * 86_400).await?;
    }
    info!(
        trees = report.trees_removed,
        blobs = report.blobs.removed,
        bytes = report.blobs.bytes_removed,
        dry_run,
        "garbage collection finished"
    );
    Ok(report)
}

#[derive(Debug, Default, Serialize)]
pub struct VerifyReport {
    pub checked: u64,
    pub bytes: u64,
    /// Blobs whose content no longer matches their checksum.
    pub corrupt: Vec<String>,
    /// Blobs a snapshot or upload refers to that are not in the pool.
    pub missing: Vec<String>,
}

/// Re-hashes every blob in the pool and checks that every referenced blob
/// exists.
pub async fn verify_pool(ctx: &Context) -> Result<VerifyReport> {
    let blobs = ctx.store.list().await?;
    let referenced = ctx.db.referenced_blobs().await?;
    let present: HashSet<&str> = blobs.iter().map(|b| b.sha256.as_str()).collect();
    let mut missing: Vec<String> = referenced.iter().filter(|s| !present.contains(s.as_str())).cloned().collect();
    missing.sort();
    for m in &missing {
        warn!(blob = %m, "referenced blob is missing from the pool");
    }
    let store = ctx.store.clone();
    let mut report = tokio::task::spawn_blocking(move || {
        let mut r = VerifyReport::default();
        let mut buf = vec![0u8; 1 << 20];
        for b in blobs {
            let Some(path) = store.local_path(&b.sha256) else { continue };
            let mut h = Hasher::new(ChecksumAlgo::Sha256);
            let ok = (|| -> std::io::Result<bool> {
                use std::io::Read;
                let mut f = std::fs::File::open(&path)?;
                loop {
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    h.update(&buf[..n]);
                }
                Ok(h.finalize().value == b.sha256)
            })()
            .unwrap_or(false);
            r.checked += 1;
            r.bytes += b.size;
            if !ok {
                warn!(blob = %b.sha256, "corrupt blob");
                r.corrupt.push(b.sha256);
            }
        }
        r
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))?;
    report.missing = missing;
    info!(checked = report.checked, corrupt = report.corrupt.len(), missing = report.missing.len(), "pool verified");
    Ok(report)
}

#[derive(Debug, Default, Serialize)]
pub struct Amount {
    pub blobs: u64,
    pub bytes: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct DiskSpace {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct UsageReport {
    pub repositories: Vec<rr_db::RepositoryUsage>,
    /// Distinct blobs referenced by any snapshot or upload.
    pub referenced: Amount,
    /// Everything in the pool.
    pub pool: Amount,
    /// In the pool but referenced by nothing: what `gc` would free (after
    /// the grace period).
    pub unreferenced: Amount,
    /// The file system holding the data directory.
    pub disk: Option<DiskSpace>,
}

/// Size and free space of the file system holding `path`.
pub fn disk_space(path: &Path) -> Option<DiskSpace> {
    let st = rustix::fs::statvfs(path).ok()?;
    Some(DiskSpace {
        total_bytes: st.f_blocks.saturating_mul(st.f_frsize),
        free_bytes: st.f_bavail.saturating_mul(st.f_frsize),
    })
}

/// Disk usage per repository and of the pool. Lists the whole pool, so it
/// takes a moment on large installations; it changes nothing.
pub async fn usage(ctx: &Context) -> Result<UsageReport> {
    let repositories = ctx.db.usage_by_repository().await?;
    let (n, bytes) = ctx.db.referenced_totals().await?;
    let referenced_set = ctx.db.referenced_blobs().await?;
    let mut r = UsageReport {
        repositories,
        referenced: Amount { blobs: n as u64, bytes: bytes as u64 },
        disk: disk_space(&ctx.paths.root),
        ..Default::default()
    };
    for b in ctx.store.list().await? {
        r.pool.blobs += 1;
        r.pool.bytes += b.size;
        if !referenced_set.contains(&b.sha256) {
            r.unreferenced.blobs += 1;
            r.unreferenced.bytes += b.size;
        }
    }
    Ok(r)
}

#[derive(Debug, Default, Serialize)]
pub struct ImportReport {
    pub files: u64,
    pub new_blobs: u64,
    pub bytes: u64,
}

/// Adds all regular files below `dir` to the pool (e.g. an existing reposync
/// or rsync tree), so the next sync does not download them again. SHA-1
/// aliases are recorded for repositories that use SHA-1 checksums.
pub async fn import_tree(ctx: &Context, dir: &Path, mode: IngestMode) -> Result<ImportReport> {
    let _lock = lock::data_shared(&ctx.paths.root)?;
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| SyncError::Other(format!("{}: {e}", d.display())))? {
            let e = e.map_err(|e| SyncError::Other(e.to_string()))?;
            let ft = e.file_type().map_err(|e| SyncError::Other(e.to_string()))?;
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                files.push(e.path());
            }
        }
    }
    let mut report = ImportReport::default();
    let mut aliases = Vec::new();
    let expect = Expect::none().with_also(&[ChecksumAlgo::Sha1]);
    for (i, f) in files.iter().enumerate() {
        let info = ctx.store.ingest_file(f, &expect, mode).await?;
        report.files += 1;
        report.bytes += info.size;
        if !info.existed {
            report.new_blobs += 1;
        }
        for c in &info.checksums {
            aliases.push((c.algo.name().to_string(), c.value.clone(), info.sha256.clone()));
        }
        if aliases.len() >= 1000 {
            ctx.db.add_checksum_aliases(&aliases).await?;
            aliases.clear();
        }
        if (i + 1) % 1000 == 0 {
            info!("imported {}/{} files", i + 1, files.len());
        }
    }
    ctx.db.add_checksum_aliases(&aliases).await?;
    Ok(report)
}
