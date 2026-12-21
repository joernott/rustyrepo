//! RPM repository sync (strategy `mirror`; `prune` builds on the same steps).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use rr_core::model::{RemoteSpec, RepositorySpec};
use rr_core::{Checksum, ChecksumAlgo, RelPath};
use rr_db::{RepositoryRow, SnapshotEntry};
use rr_fetch::{FileReq, Transport};
use rr_pgp::Keyring;
use rr_rpm::RepoMd;
use rr_rpm::compress::{Compression, limited_decoder, output_limit};
use rr_rpm::primary::PrimaryPackage;
use rr_store::{BlobInfo, BlobStore, Expect};
use tracing::{info, warn};

use crate::fetch::{FetchSet, fetch_optional, fetch_required, fetch_set, read_blob};
use crate::report::SyncReport;
use crate::{Context, Result, SyncError};

pub const REPOMD: &str = "repodata/repomd.xml";

/// The verified top-level metadata of an upstream RPM repository.
pub struct Upstream {
    pub repomd_blob: BlobInfo,
    pub repomd_bytes: Vec<u8>,
    pub repomd: RepoMd,
    pub asc: Option<BlobInfo>,
    pub key: Option<BlobInfo>,
    pub signature: Option<String>,
    /// Identifies the upstream state (detects "no change").
    pub token: String,
}

pub(crate) fn rel(p: &str) -> RelPath {
    RelPath::new(p).expect("static path")
}

pub async fn fetch_upstream(ctx: &Context, transport: &Arc<dyn Transport>, remote: &RemoteSpec) -> Result<Upstream> {
    let repomd_blob = fetch_required(ctx, transport, FileReq::new(rel(REPOMD), Expect::none())).await?;
    let repomd_bytes = read_blob(ctx.store.as_ref(), &repomd_blob).await?;
    let asc = fetch_optional(ctx, transport, FileReq::new(rel("repodata/repomd.xml.asc"), Expect::none())).await?;
    let key = fetch_optional(ctx, transport, FileReq::new(rel("repodata/repomd.xml.key"), Expect::none())).await?;
    let mut signature = None;
    if !remote.gpg_keys.is_empty() {
        let keyring = Keyring::from_files(&remote.gpg_keys)?;
        let asc = asc.as_ref().ok_or_else(|| {
            SyncError::Upstream("repomd.xml is not signed (no repomd.xml.asc), but gpg_keys are configured".into())
        })?;
        let sig = read_blob(ctx.store.as_ref(), asc).await?;
        let v = keyring
            .verify_detached(&repomd_bytes, &sig)
            .map_err(|e| SyncError::Upstream(format!("repomd.xml signature: {e}")))?;
        info!(key = %v.signer_fingerprint, "repomd.xml signature verified");
        signature = Some(v.signer_fingerprint);
    }
    let repomd = RepoMd::parse_bytes(&repomd_bytes)?;
    if let Some(d) = repomd.data.iter().find(|d| d.location_base.is_some()) {
        return Err(SyncError::Upstream(format!("{}: xml:base locations are not supported", d.data_type)));
    }
    let token = format!("{}{}", repomd_blob.sha256, asc.as_ref().map(|a| format!("+{}", a.sha256)).unwrap_or_default());
    Ok(Upstream { repomd_blob, repomd_bytes, repomd, asc, key, signature, token })
}

/// Requests for all metadata files listed in repomd.xml.
pub fn metadata_requests(md: &RepoMd) -> Vec<FileReq> {
    let mut seen = HashSet::new();
    md.data
        .iter()
        .filter(|d| seen.insert(d.location.clone()))
        .map(|d| FileReq::new(d.location.clone(), Expect::new(d.size, Some(d.checksum.clone()))))
        .collect()
}

/// Parses the primary metadata from the pool.
pub async fn read_primary(
    ctx: &Context,
    md: &RepoMd,
    files: &HashMap<RelPath, BlobInfo>,
) -> Result<Vec<PrimaryPackage>> {
    let p =
        md.get("primary").ok_or_else(|| SyncError::Upstream("repomd.xml has no parseable primary metadata".into()))?;
    let info = files.get(&p.location).ok_or_else(|| SyncError::Other("primary not fetched".into()))?;
    let path = ctx.store.local_path(&info.sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
    let comp = Compression::from_path(p.location.as_str());
    let limit = output_limit(info.size, p.open_size);
    let pkgs = tokio::task::spawn_blocking(move || -> Result<Vec<PrimaryPackage>> {
        let f = std::fs::File::open(&path).map_err(|e| SyncError::Other(format!("{}: {e}", path.display())))?;
        let r = limited_decoder(f, comp, limit).map_err(|e| SyncError::Upstream(format!("primary: {e}")))?;
        Ok(rr_rpm::primary::parse_all(r)?)
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    let mut seen = HashSet::new();
    for p in &pkgs {
        if p.location_base.is_some() {
            return Err(SyncError::Upstream(format!("{}: xml:base locations are not supported", p.nevra())));
        }
        if !seen.insert(&p.location) {
            return Err(SyncError::Upstream(format!("location {} is listed twice", p.location)));
        }
    }
    Ok(pkgs)
}

pub fn package_request(p: &PrimaryPackage) -> FileReq {
    FileReq::new(p.location.clone(), Expect::new(Some(p.size_package), Some(p.checksum.clone())))
}

/// Installer images listed in `.treeinfo`.
async fn treeinfo_requests(ctx: &Context, transport: &Arc<dyn Transport>) -> Result<(Option<BlobInfo>, Vec<FileReq>)> {
    let Some(ti) = fetch_optional(ctx, transport, FileReq::new(rel(".treeinfo"), Expect::none())).await? else {
        warn!("treeinfo enabled, but upstream has no .treeinfo");
        return Ok((None, Vec::new()));
    };
    let text = String::from_utf8_lossy(&read_blob(ctx.store.as_ref(), &ti).await?).into_owned();
    let files = rr_rpm::treeinfo::parse_checksums(&text)?;
    let reqs = files.into_iter().map(|f| FileReq::new(f.path, Expect::checksum(f.checksum))).collect();
    Ok((Some(ti), reqs))
}

/// Installer tree (`.treeinfo` and its images) when enabled on the remote.
pub(crate) async fn fetch_tree(
    ctx: &Context,
    transport: &Arc<dyn Transport>,
    remote: &RemoteSpec,
) -> Result<(FetchSet, Option<BlobInfo>)> {
    if !remote.treeinfo {
        return Ok((FetchSet::default(), None));
    }
    let (ti, reqs) = treeinfo_requests(ctx, transport).await?;
    let set = fetch_set(ctx, transport, reqs, "installer images").await?;
    fail_on(&set, "installer images")?;
    if let Some((r, _, reason)) = set.inaccessible.first() {
        return Err(SyncError::Upstream(format!("installer image {} is not accessible: {reason}", r.path)));
    }
    Ok((set, ti))
}

pub(crate) fn entry(path: &RelPath, info: &BlobInfo, kind: &str) -> SnapshotEntry {
    SnapshotEntry { path: path.to_string(), sha256: info.sha256.clone(), size: info.size as i64, kind: kind.into() }
}

pub(crate) fn fail_on(set: &FetchSet, what: &str) -> Result<()> {
    if let Some(e) = set.first_error() {
        return Err(SyncError::Upstream(format!("{what}: {e}")));
    }
    Ok(())
}

/// Strategy `mirror`: upstream metadata and signature stay byte-identical.
pub async fn sync_mirror(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    remote: &RemoteSpec,
    transport: Arc<dyn Transport>,
    force: bool,
    job_id: Option<i64>,
) -> Result<SyncReport> {
    let started = Instant::now();
    let mut report = SyncReport { repository: repo.name.clone(), ..Default::default() };
    info!(upstream = %transport.describe(), "syncing {}", repo.name);
    let up = fetch_upstream(ctx, &transport, remote).await?;
    report.signature = up.signature.clone();
    let mut token = up.token.clone();
    if spec.resign {
        let key = spec.signing_key.as_deref().ok_or_else(|| SyncError::Config("resign needs signing_key".into()))?;
        let row = ctx.db.signing_key(key).await?;
        token = format!("{token}|{}", crate::rpm_prune::settings_token(spec, &row.fingerprint));
    }
    let latest = ctx.db.latest_snapshot(repo.id).await?;
    if !force && latest.as_ref().and_then(|s| s.upstream_token.as_deref()) == Some(token.as_str()) {
        info!("upstream unchanged since snapshot #{}", latest.as_ref().unwrap().id);
        report.published = crate::publish::publish_latest(ctx, repo.id).await?;
        report.duration_secs = started.elapsed().as_secs_f64();
        return Ok(report);
    }

    // Metadata
    let md_set = fetch_set(ctx, &transport, metadata_requests(&up.repomd), "metadata files").await?;
    fail_on(&md_set, "metadata")?;
    if let Some((r, _, reason)) = md_set.inaccessible.first() {
        return Err(SyncError::Upstream(format!("metadata file {} is not accessible: {reason}", r.path)));
    }
    let packages = read_primary(ctx, &up.repomd, &md_set.stored).await?;
    info!("upstream lists {} packages", packages.len());

    // Packages
    let pkg_set = fetch_set(ctx, &transport, packages.iter().map(package_request).collect(), "packages").await?;
    fail_on(&pkg_set, "packages")?;
    if !pkg_set.inaccessible.is_empty() {
        let (r, status, reason) = &pkg_set.inaccessible[0];
        return Err(SyncError::Upstream(format!(
            "{} packages are not accessible, e.g. {} ({}{reason}); use strategy `prune` with on_inaccessible = \"skip\" for partial-access repositories",
            pkg_set.inaccessible.len(),
            r.path,
            status.map(|s| format!("HTTP {s} ")).unwrap_or_default(),
        )));
    }

    let (tree_set, treeinfo) = fetch_tree(ctx, &transport, remote).await?;

    // Snapshot
    let mut entries = vec![entry(&rel(REPOMD), &up.repomd_blob, "metadata")];
    if spec.resign {
        // Same repomd.xml bytes, our signature and key.
        let key = spec.signing_key.as_deref().unwrap_or_default();
        let signed = crate::rpm_prune::sign_repomd(ctx, key, &up.repomd_bytes).await?;
        info!(key = %signed.fingerprint, "re-signed repomd.xml");
        entries.push(entry(&rel("repodata/repomd.xml.asc"), &signed.asc, "metadata"));
        entries.push(entry(&rel("repodata/repomd.xml.key"), &signed.key, "metadata"));
    } else {
        if let Some(a) = &up.asc {
            entries.push(entry(&rel("repodata/repomd.xml.asc"), a, "metadata"));
        }
        if let Some(k) = &up.key {
            entries.push(entry(&rel("repodata/repomd.xml.key"), k, "metadata"));
        }
    }
    for (p, i) in &md_set.stored {
        entries.push(entry(p, i, "metadata"));
    }
    for (p, i) in &pkg_set.stored {
        entries.push(entry(p, i, "package"));
    }
    if let Some(ti) = &treeinfo {
        entries.push(entry(&rel(".treeinfo"), ti, "other"));
    }
    for (p, i) in &tree_set.stored {
        entries.push(entry(p, i, "other"));
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries.dedup_by(|a, b| a.path == b.path);

    for s in [&md_set, &pkg_set, &tree_set] {
        report.downloaded_files += s.downloaded_files;
        report.downloaded_bytes += s.downloaded_bytes;
        report.reused_files += s.reused_files;
        report.retries += s.retries;
    }
    report.changed = true;
    report.packages = packages.len() as u64;
    report.files = entries.len() as u64;
    report.total_bytes = entries.iter().map(|e| e.size as u64).sum();
    finish_snapshot(ctx, repo, spec, Some(&transport), &token, entries, &mut report, job_id, started).await?;
    Ok(report)
}

/// Stores the snapshot, cleans the staging area, publishes and applies retention.
#[allow(clippy::too_many_arguments)]
pub async fn finish_snapshot(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    transport: Option<&Arc<dyn Transport>>,
    token: &str,
    entries: Vec<SnapshotEntry>,
    report: &mut SyncReport,
    job_id: Option<i64>,
    started: Instant,
) -> Result<()> {
    report.duration_secs = started.elapsed().as_secs_f64();
    let summary = serde_json::to_value(&*report).unwrap_or_default();
    let id = ctx.db.create_snapshot(repo.id, job_id, Some(token), &summary, &entries).await?;
    report.snapshot_id = Some(id);
    info!("created snapshot #{id} ({} files)", entries.len());
    if let Some(transport) = transport {
        let keep: HashSet<RelPath> = entries.iter().filter_map(|e| RelPath::new(&e.path).ok()).collect();
        if let Err(e) = transport.cleanup(&keep).await {
            warn!("staging cleanup failed: {e}");
        }
    }
    report.published = crate::publish::publish_latest(ctx, repo.id).await?;
    crate::maint::apply_retention(ctx, repo.id, spec).await?;
    report.duration_secs = started.elapsed().as_secs_f64();
    Ok(())
}

/// Checksum helper used by tests and import.
pub fn sha256_of(data: &[u8]) -> Checksum {
    Checksum::of(ChecksumAlgo::Sha256, data)
}
