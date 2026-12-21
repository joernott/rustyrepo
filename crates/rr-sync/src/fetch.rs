//! Fetching sets of files with pool reuse, progress logging and
//! failure classification.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use rr_core::{ChecksumAlgo, RelPath};
use rr_fetch::{FetchError, FileReq, Outcome, Progress, Transport};
use rr_store::{BlobInfo, BlobStore};
use tracing::{Instrument, info};

use crate::{Context, Result};

#[derive(Debug, Default)]
pub struct FetchSet {
    pub stored: HashMap<RelPath, BlobInfo>,
    pub inaccessible: Vec<(FileReq, Option<u16>, String)>,
    pub errors: Vec<(FileReq, FetchError)>,
    pub downloaded_files: u64,
    pub downloaded_bytes: u64,
    pub reused_files: u64,
    pub retries: u64,
}

impl FetchSet {
    /// Adds the results of another fetch.
    pub fn merge(&mut self, other: FetchSet) {
        self.stored.extend(other.stored);
        self.inaccessible.extend(other.inaccessible);
        self.errors.extend(other.errors);
        self.downloaded_files += other.downloaded_files;
        self.downloaded_bytes += other.downloaded_bytes;
        self.reused_files += other.reused_files;
        self.retries += other.retries;
    }

    pub fn first_error(&self) -> Option<String> {
        let n = self.errors.len();
        self.errors.first().map(|(r, e)| {
            if n > 1 { format!("{}: {e} (and {} more errors)", r.path, n - 1) } else { format!("{}: {e}", r.path) }
        })
    }
}

/// Looks up a blob already in the pool for the expected checksum.
pub async fn existing_blob(ctx: &Context, req: &FileReq) -> Result<Option<BlobInfo>> {
    let Some(c) = &req.expect.checksum else { return Ok(None) };
    let sha = if c.algo == ChecksumAlgo::Sha256 {
        Some(c.value.clone())
    } else {
        ctx.db.checksum_alias(c.algo.name(), &c.value).await?
    };
    let Some(sha) = sha else { return Ok(None) };
    match ctx.store.size(&sha).await? {
        Some(size) if req.expect.size.is_none_or(|s| s == size) => {
            Ok(Some(BlobInfo { sha256: sha, size, existed: true, checksums: Vec::new() }))
        }
        _ => Ok(None),
    }
}

/// Fetches all requests that are not yet in the pool.
pub async fn fetch_set(
    ctx: &Context,
    transport: &Arc<dyn Transport>,
    reqs: Vec<FileReq>,
    what: &str,
) -> Result<FetchSet> {
    let mut set = FetchSet::default();
    let mut todo = Vec::new();
    for r in reqs {
        match existing_blob(ctx, &r).await? {
            Some(info) => {
                set.reused_files += 1;
                set.stored.insert(r.path.clone(), info);
            }
            None => todo.push(r),
        }
    }
    if todo.is_empty() {
        return Ok(set);
    }
    let total = todo.len();
    info!("downloading {total} {what} ({} already in the pool)", set.reused_files);
    let progress = Arc::new(Progress::default());
    let logger = {
        let progress = progress.clone();
        let what = what.to_string();
        let span = tracing::Span::current();
        // `instrument`, not `span.enter()`: a guard held across `.await`
        // corrupts the span stack when the task moves between threads.
        tokio::spawn(
            async move {
                let mut t = tokio::time::interval(Duration::from_secs(15));
                t.tick().await;
                loop {
                    t.tick().await;
                    let (done, failed, bytes, _) = progress.snapshot();
                    info!("{what}: {}/{total} files, {}", done + failed, crate::report::human_bytes(bytes));
                }
            }
            .instrument(span),
        )
    };
    let results = transport.fetch_many(todo, ctx.blob_store(), progress.clone()).await;
    logger.abort();
    let mut aliases = Vec::new();
    for (req, res) in results {
        match res {
            Ok(Outcome::Stored(info)) => {
                if let Some(c) = &req.expect.checksum
                    && c.algo != ChecksumAlgo::Sha256
                {
                    aliases.push((c.algo.name().to_string(), c.value.clone(), info.sha256.clone()));
                }
                set.downloaded_files += 1;
                set.stored.insert(req.path.clone(), info);
            }
            Ok(Outcome::Inaccessible { status, reason }) => set.inaccessible.push((req, status, reason)),
            Err(e) => set.errors.push((req, e)),
        }
    }
    let (_, _, bytes, retries) = progress.snapshot();
    set.downloaded_bytes = bytes;
    set.retries = retries;
    if !aliases.is_empty() {
        ctx.db.add_checksum_aliases(&aliases).await?;
    }
    Ok(set)
}

/// Fetches a single file that must exist.
pub async fn fetch_required(ctx: &Context, transport: &Arc<dyn Transport>, req: FileReq) -> Result<BlobInfo> {
    if let Some(info) = existing_blob(ctx, &req).await? {
        return Ok(info);
    }
    match transport.fetch(&req, ctx.store.as_ref(), &Progress::default()).await? {
        Outcome::Stored(info) => Ok(info),
        Outcome::Inaccessible { status, reason } => Err(crate::SyncError::Upstream(format!(
            "{} is not accessible ({}{reason})",
            req.path,
            status.map(|s| format!("HTTP {s} ")).unwrap_or_default()
        ))),
    }
}

/// Fetches an optional file. Returns None when upstream does not have it.
pub async fn fetch_optional(ctx: &Context, transport: &Arc<dyn Transport>, req: FileReq) -> Result<Option<BlobInfo>> {
    match transport.fetch(&req, ctx.store.as_ref(), &Progress::default()).await? {
        Outcome::Stored(info) => Ok(Some(info)),
        Outcome::Inaccessible { .. } => Ok(None),
    }
}

/// Reads a stored blob.
pub async fn read_blob(store: &dyn BlobStore, info: &BlobInfo) -> Result<Vec<u8>> {
    Ok(store.read(&info.sha256).await?)
}
