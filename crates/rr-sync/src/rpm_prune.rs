//! RPM strategy `prune`: keep the packages we may (and want to) download,
//! rewrite the metadata for exactly that set and sign it with our key.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rr_core::model::{OnInaccessible, RemoteSpec, RepositorySpec, Threshold};
use rr_core::{Checksum, ChecksumAlgo, RelPath};
use rr_db::RepositoryRow;
use rr_fetch::{FileReq, Transport};
use rr_rpm::compress::{Compression, Encoder, HashWriter, limited_decoder, output_limit};
use rr_rpm::primary::PrimaryPackage;
use rr_rpm::prune::Nevra;
use rr_rpm::repomd::{RepoMd, RepoMdData};
use rr_store::{BlobInfo, BlobStore, Expect, IngestMode};
use tracing::{info, warn};

use crate::fetch::{FetchSet, existing_blob, fetch_set};
use crate::report::{SkippedPackage, SyncReport};
use crate::rpm::{REPOMD, Upstream, entry, fail_on, fetch_upstream, package_request, read_primary, rel};
use crate::{Context, Result, SyncError};

/// Metadata types that are dropped: databases and zchunk variants would
/// describe the unfiltered package set, delta RPMs reference removed builds.
pub fn dropped_type(t: &str) -> bool {
    t.ends_with("_db") || t.ends_with("_zck") || matches!(t, "prestodelta" | "deltainfo")
}

/// Which rewrite a metadata type needs.
enum Rewrite {
    Primary,
    ByPkgid,
    UpdateInfo,
    PassThrough,
}

fn rewrite_of(t: &str) -> Rewrite {
    match t {
        "primary" => Rewrite::Primary,
        "filelists" | "other" | "filelists_ext" => Rewrite::ByPkgid,
        "updateinfo" => Rewrite::UpdateInfo,
        _ => Rewrite::PassThrough,
    }
}

/// Streams a pool blob through `filter` into a new pool blob and returns its
/// repomd entry.
pub async fn rewrite_metadata<F>(ctx: &Context, src: &RepoMdData, blob: &BlobInfo, filter: F) -> Result<RepoMdData>
where
    F: FnOnce(Box<dyn BufRead>, &mut dyn Write) -> rr_rpm::Result<u64> + Send + 'static,
{
    let input = ctx.store.local_path(&blob.sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
    let comp = match Compression::from_path(src.location.as_str()) {
        Compression::Zck => return Err(SyncError::Upstream(format!("{}: zchunk cannot be rewritten", src.location))),
        c => c,
    };
    let tmp_dir = ctx.paths.tmp.clone();
    let data_type = src.data_type.clone();
    let limit = output_limit(blob.size, src.open_size);
    let (tmp, open_checksum, open_size) = tokio::task::spawn_blocking(move || -> Result<_> {
        let io = |e: std::io::Error| SyncError::Other(format!("rewriting {data_type}: {e}"));
        let reader = limited_decoder(std::fs::File::open(&input).map_err(io)?, comp, limit).map_err(io)?;
        let tmp = tempfile::NamedTempFile::new_in(&tmp_dir).map_err(io)?;
        let file = std::io::BufWriter::with_capacity(256 * 1024, tmp.reopen().map_err(io)?);
        let enc = Encoder::new(file, comp).map_err(io)?;
        let mut h = HashWriter::new(enc);
        filter(reader, &mut h).map_err(|e| SyncError::Upstream(format!("{data_type}: {e}")))?;
        let (enc, open_checksum, open_size) = h.finish();
        let mut file = enc.finish().map_err(io)?;
        file.flush().map_err(io)?;
        file.into_inner().map_err(|e| io(e.into_error()))?.sync_all().map_err(io)?;
        Ok((tmp, open_checksum, open_size))
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    let info = ctx.store.ingest_file(tmp.path(), &Expect::none(), IngestMode::Hardlink).await?;
    drop(tmp);
    let base = src.location.as_str().rsplit('/').next().unwrap_or_default();
    let base = match base.split_once('-') {
        Some((h, rest)) if h.len() >= 32 && h.bytes().all(|b| b.is_ascii_hexdigit()) => rest,
        _ => base,
    };
    Ok(RepoMdData {
        data_type: src.data_type.clone(),
        checksum: Checksum::sha256(&info.sha256).expect("sha256 from store"),
        open_checksum: Some(open_checksum),
        header_checksum: None,
        location: RelPath::new(&format!("repodata/{}-{base}", info.sha256))
            .map_err(|e| SyncError::Upstream(e.to_string()))?,
        location_base: None,
        timestamp: src.timestamp,
        size: Some(info.size),
        open_size: Some(open_size),
        header_size: None,
        database_version: None,
    })
}

/// Our signature and public key for a repomd.xml we serve.
pub struct Signed {
    pub repomd: BlobInfo,
    pub asc: BlobInfo,
    pub key: BlobInfo,
    pub fingerprint: String,
}

pub async fn sign_repomd(ctx: &Context, key_name: &str, repomd: &[u8]) -> Result<Signed> {
    let (signer, row) = ctx.signer(key_name).await?;
    let data = repomd.to_vec();
    let asc = tokio::task::spawn_blocking(move || signer.sign_detached(&data))
        .await
        .map_err(|e| SyncError::Other(e.to_string()))??;
    Ok(Signed {
        repomd: ctx.store.put_bytes(repomd, &Expect::none()).await?,
        asc: ctx.store.put_bytes(asc.as_bytes(), &Expect::none()).await?,
        key: ctx.store.put_bytes(row.public_key.as_bytes(), &Expect::none()).await?,
        fingerprint: row.fingerprint,
    })
}

/// Hash of the settings that change the output for unchanged upstream data.
pub fn settings_token(spec: &RepositorySpec, key_fingerprint: &str) -> String {
    let v = serde_json::json!({ "filters": spec.filters, "strategy": spec.strategy, "resign": spec.resign, "key": key_fingerprint });
    Checksum::of(ChecksumAlgo::Sha256, v.to_string().as_bytes()).value[..16].to_string()
}

/// A remote with its transport, as used by `prune` and `rebuild`.
pub struct RemoteSource<'a> {
    pub id: i64,
    pub spec: &'a RemoteSpec,
    pub transport: Arc<dyn Transport>,
}

/// Upstream packages after filters and the inaccessible-package safeguards.
pub struct Selection {
    pub up: Upstream,
    /// Metadata files we keep or rewrite (dropped types removed), fetched.
    pub md: Vec<RepoMdData>,
    pub md_set: FetchSet,
    pub listed_count: usize,
    /// Packages we publish (fetched).
    pub kept: Vec<PrimaryPackage>,
    pub pkg_set: FetchSet,
}

/// Recheck window for skipped packages and whether any skip is due.
pub async fn skips_due(
    ctx: &Context,
    src: &RemoteSource<'_>,
) -> Result<(HashMap<String, rr_db::SkipEntry>, Duration, bool)> {
    let recheck = src
        .spec
        .recheck_inaccessible
        .as_deref()
        .and_then(rr_core::time::parse_duration)
        .unwrap_or(Duration::from_secs(7 * 86400));
    let now = rr_core::time::now();
    let skips: HashMap<String, rr_db::SkipEntry> =
        ctx.db.skip_entries(src.id).await?.into_iter().map(|s| (s.path.clone(), s)).collect();
    let any_due = skips.values().any(|s| s.last_checked + recheck.as_secs() as i64 <= now);
    Ok((skips, recheck, any_due))
}

/// Fetches the wanted packages and applies the skip list and the
/// inaccessible-package safeguards (format-independent). `listed` are all
/// package paths upstream lists (skip entries for others are removed).
pub async fn fetch_with_safeguards(
    ctx: &Context,
    src: &RemoteSource<'_>,
    wanted: Vec<FileReq>,
    listed: &HashSet<String>,
    report: &mut SyncReport,
) -> Result<FetchSet> {
    let remote = src.spec;
    let (skips, recheck, _) = skips_due(ctx, src).await?;
    let now = rr_core::time::now();
    let due = |s: &rr_db::SkipEntry| s.last_checked + recheck.as_secs() as i64 <= now;
    let wanted_count = wanted.len();
    // Skip-listed packages are not requested again until the recheck is due.
    let mut reqs = Vec::new();
    for req in wanted {
        let path = req.path.to_string();
        if remote.on_inaccessible == OnInaccessible::Skip
            && let Some(s) = skips.get(&path)
            && !due(s)
            && existing_blob(ctx, &req).await?.is_none()
        {
            report.skipped.push(SkippedPackage { path, reason: s.reason.clone(), cached: true });
            continue;
        }
        reqs.push(req);
    }
    let pkg_set = fetch_set(ctx, &src.transport, reqs, "packages").await?;
    fail_on(&pkg_set, "packages")?;
    for (req, status, reason) in &pkg_set.inaccessible {
        let path = req.path.to_string();
        let reason = match status {
            Some(s) => format!("HTTP {s}"),
            None => reason.clone(),
        };
        if remote.on_inaccessible == OnInaccessible::Skip {
            ctx.db.record_skip(src.id, &path, &reason, status.map(i64::from)).await?;
        }
        if !skips.contains_key(&path) {
            report.warnings.push(format!("newly inaccessible: {path} ({reason})"));
        }
        report.skipped.push(SkippedPackage { path, reason, cached: false });
    }
    for path in pkg_set.stored.keys() {
        if skips.contains_key(path.as_str()) {
            info!("{path} is accessible again");
            ctx.db.clear_skip(src.id, path.as_str()).await?;
        }
    }
    for path in skips.keys().filter(|p| !listed.contains(*p)) {
        ctx.db.clear_skip(src.id, path).await?;
    }
    if !report.skipped.is_empty() {
        if remote.on_inaccessible == OnInaccessible::Fail {
            let s = &report.skipped[0];
            return Err(SyncError::Upstream(format!(
                "{} packages are not accessible, e.g. {} ({}); set on_inaccessible = \"skip\" on remote {} to publish the accessible subset",
                report.skipped.len(),
                s.path,
                s.reason,
                remote.name
            )));
        }
        let limit = remote.max_inaccessible.as_deref().and_then(Threshold::parse);
        if let Some(t) = limit
            && t.exceeded(report.skipped.len() as u64, wanted_count as u64)
        {
            return Err(SyncError::Upstream(format!(
                "{} of {} packages are inaccessible, more than max_inaccessible = {}; keeping the previous snapshot",
                report.skipped.len(),
                wanted_count,
                remote.max_inaccessible.as_deref().unwrap_or_default()
            )));
        }
        warn!("{} of {} packages are inaccessible and left out", report.skipped.len(), wanted_count);
    }
    Ok(pkg_set)
}

/// Fetches metadata and the wanted packages, maintaining the skip list.
pub async fn select(
    ctx: &Context,
    spec: &RepositorySpec,
    src: &RemoteSource<'_>,
    up: Upstream,
    report: &mut SyncReport,
) -> Result<Selection> {
    let transport = &src.transport;
    let md: Vec<RepoMdData> = up.repomd.data.iter().filter(|d| !dropped_type(&d.data_type)).cloned().collect();
    let md_reqs: Vec<FileReq> = {
        let mut seen = HashSet::new();
        md.iter()
            .filter(|d| seen.insert(d.location.clone()))
            .map(|d| FileReq::new(d.location.clone(), Expect::new(d.size, Some(d.checksum.clone()))))
            .collect()
    };
    let md_set = fetch_set(ctx, transport, md_reqs, "metadata files").await?;
    fail_on(&md_set, "metadata")?;
    if let Some((r, _, reason)) = md_set.inaccessible.first() {
        return Err(SyncError::Upstream(format!("metadata file {} is not accessible: {reason}", r.path)));
    }
    let listed = read_primary(ctx, &up.repomd, &md_set.stored).await?;
    let listed_count = listed.len();
    let listed_paths: HashSet<String> = listed.iter().map(|p| p.location.to_string()).collect();
    let mut seen_ids = HashSet::new();
    let wanted: Vec<_> = crate::filters::apply(listed, &spec.filters)
        .into_iter()
        .filter(|p| seen_ids.insert(p.checksum.value.clone()))
        .collect();
    info!("upstream lists {listed_count} packages, {} pass the filters", wanted.len());

    let reqs: Vec<FileReq> = wanted.iter().map(package_request).collect();
    let pkg_set = fetch_with_safeguards(ctx, src, reqs, &listed_paths, report).await?;
    let kept: Vec<PrimaryPackage> = wanted.into_iter().filter(|p| pkg_set.stored.contains_key(&p.location)).collect();
    Ok(Selection { up, md, md_set, listed_count, kept, pkg_set })
}

/// Upstream metadata other than primary/filelists/other: comps and others
/// pass through, updateinfo is pruned to the packages present.
pub async fn extra_metadata(
    ctx: &Context,
    sel: &Selection,
    present: Arc<HashSet<Nevra>>,
    _report: &mut SyncReport,
) -> Result<Vec<(RepoMdData, BlobInfo)>> {
    let mut out = Vec::new();
    for d in &sel.md {
        if matches!(rewrite_of(&d.data_type), Rewrite::Primary | Rewrite::ByPkgid) {
            continue;
        }
        let blob = sel.md_set.stored.get(&d.location).ok_or_else(|| SyncError::Other("metadata not fetched".into()))?;
        if matches!(rewrite_of(&d.data_type), Rewrite::UpdateInfo) {
            let k = present.clone();
            let new =
                rewrite_metadata(ctx, d, blob, move |r, w| rr_rpm::prune::filter_updateinfo(r, w, &k).map(|x| x.0))
                    .await?;
            let info = blob_of(&new);
            out.push((new, info));
        } else if d.data_type == "modules" && present.len() < sel.listed_count {
            let artifacts: HashSet<String> = present
                .iter()
                .map(|n| rr_rpm::modules::artifact_nevra(&n.name, &n.epoch, &n.version, &n.release, &n.arch))
                .collect();
            let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let dr = dropped.clone();
            let new = rewrite_metadata(ctx, d, blob, move |mut r, w| {
                let mut text = String::new();
                r.read_to_string(&mut text)?;
                let (pruned, n) = rr_rpm::modules::prune_modules(&text, &artifacts);
                dr.store(n, std::sync::atomic::Ordering::Relaxed);
                w.write_all(pruned.as_bytes())?;
                Ok(0)
            })
            .await?;
            let n = dropped.load(std::sync::atomic::Ordering::Relaxed);
            if n > 0 {
                info!("modules.yaml: dropped {n} module streams without packages");
            }
            let info = blob_of(&new);
            out.push((new, info));
        } else {
            out.push((d.clone(), blob.clone()));
        }
    }
    Ok(out)
}

fn blob_of(d: &RepoMdData) -> BlobInfo {
    BlobInfo { sha256: d.checksum.value.clone(), size: d.size.unwrap_or(0), existed: true, checksums: vec![] }
}

pub fn nevra_of(p: &PrimaryPackage) -> Nevra {
    Nevra::new(&p.name, &p.epoch, &p.version, &p.release, &p.arch)
}

/// Builds the snapshot entries for our signed repomd.xml, metadata,
/// packages and installer tree, then stores and publishes the snapshot.
#[allow(clippy::too_many_arguments)]
pub async fn finish_generated(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    remote: Option<&RemoteSource<'_>>,
    md: RepoMd,
    metadata: Vec<(RepoMdData, BlobInfo)>,
    packages: Vec<(RelPath, BlobInfo)>,
    sets: &[&FetchSet],
    token: &str,
    report: &mut SyncReport,
    job_id: Option<i64>,
    started: Instant,
) -> Result<()> {
    let xml = md.to_xml();
    let mut entries = Vec::new();
    match spec.signing_key.as_deref() {
        Some(key) => {
            let signed = sign_repomd(ctx, key, xml.as_bytes()).await?;
            info!(key = %signed.fingerprint, "signed repomd.xml");
            entries.push(entry(&rel(REPOMD), &signed.repomd, "metadata"));
            entries.push(entry(&rel("repodata/repomd.xml.asc"), &signed.asc, "metadata"));
            entries.push(entry(&rel("repodata/repomd.xml.key"), &signed.key, "metadata"));
        }
        None => {
            let b = ctx.store.put_bytes(xml.as_bytes(), &Expect::none()).await?;
            entries.push(entry(&rel(REPOMD), &b, "metadata"));
        }
    }
    for (d, b) in &metadata {
        entries.push(entry(&d.location, b, "metadata"));
    }
    report.packages = packages.len() as u64;
    for (p, b) in &packages {
        entries.push(entry(p, b, "package"));
    }
    let mut all_sets: Vec<&FetchSet> = sets.to_vec();
    let tree;
    if let Some(src) = remote {
        let (tree_set, treeinfo) = crate::rpm::fetch_tree(ctx, &src.transport, src.spec).await?;
        if let Some(ti) = &treeinfo {
            entries.push(entry(&rel(".treeinfo"), ti, "other"));
        }
        for (p, i) in &tree_set.stored {
            entries.push(entry(p, i, "other"));
        }
        tree = tree_set;
        all_sets.push(&tree);
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    entries.dedup_by(|a, b| a.path == b.path);
    for s in all_sets {
        report.downloaded_files += s.downloaded_files;
        report.downloaded_bytes += s.downloaded_bytes;
        report.reused_files += s.reused_files;
        report.retries += s.retries;
    }
    report.changed = true;
    report.files = entries.len() as u64;
    report.total_bytes = entries.iter().map(|e| e.size as u64).sum();
    let transport = remote.map(|r| r.transport.clone());
    crate::rpm::finish_snapshot(ctx, repo, spec, transport.as_ref(), token, entries, report, job_id, started).await
}

#[allow(clippy::too_many_arguments)]
pub async fn sync_prune(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    src: RemoteSource<'_>,
    force: bool,
    job_id: Option<i64>,
) -> Result<SyncReport> {
    let started = Instant::now();
    let mut report = SyncReport { repository: repo.name.clone(), ..Default::default() };
    info!(upstream = %src.transport.describe(), "syncing {} (prune)", repo.name);
    let key_name = spec.signing_key.as_deref().ok_or_else(|| SyncError::Config("prune needs signing_key".into()))?;
    let key_row = ctx.db.signing_key(key_name).await?;

    let up: Upstream = fetch_upstream(ctx, &src.transport, src.spec).await?;
    report.signature = up.signature.clone();
    let token = format!("{}|{}", up.token, settings_token(spec, &key_row.fingerprint));
    let (_, _, any_due) = skips_due(ctx, &src).await?;
    let latest = ctx.db.latest_snapshot(repo.id).await?;
    if !force && latest.as_ref().and_then(|s| s.upstream_token.as_deref()) == Some(token.as_str()) && !any_due {
        info!("upstream unchanged since snapshot #{}", latest.as_ref().unwrap().id);
        report.published = crate::publish::publish_latest(ctx, repo.id).await?;
        report.duration_secs = started.elapsed().as_secs_f64();
        return Ok(report);
    }

    let sel = select(ctx, spec, &src, up, &mut report).await?;
    let locations: Arc<HashSet<String>> = Arc::new(sel.kept.iter().map(|p| p.location.to_string()).collect());
    let pkgids: Arc<HashSet<String>> = Arc::new(sel.kept.iter().map(|p| p.checksum.value.clone()).collect());
    let nevras: Arc<HashSet<Nevra>> = Arc::new(sel.kept.iter().map(nevra_of).collect());

    // primary/filelists/other are filtered; the rest keeps upstream order.
    let extra = extra_metadata(ctx, &sel, nevras.clone(), &mut report).await?;
    let mut extra_iter = extra.into_iter();
    let mut md =
        RepoMd { revision: sel.up.repomd.revision.clone(), tags: sel.up.repomd.tags.clone(), data: Vec::new() };
    let mut metadata = Vec::new();
    for d in &sel.md {
        let blob = sel.md_set.stored.get(&d.location).ok_or_else(|| SyncError::Other("metadata not fetched".into()))?;
        let (new, info) = match rewrite_of(&d.data_type) {
            Rewrite::Primary => {
                let k = locations.clone();
                let n =
                    rewrite_metadata(ctx, d, blob, move |r, w| rr_rpm::prune::filter_primary(r, w, &k).map(|x| x.0))
                        .await?;
                let b = blob_of(&n);
                (n, b)
            }
            Rewrite::ByPkgid => {
                let k = pkgids.clone();
                let n =
                    rewrite_metadata(ctx, d, blob, move |r, w| rr_rpm::prune::filter_by_pkgid(r, w, &k).map(|x| x.0))
                        .await?;
                let b = blob_of(&n);
                (n, b)
            }
            _ => extra_iter.next().expect("extra metadata in upstream order"),
        };
        md.data.push(new.clone());
        metadata.push((new, info));
    }
    let packages: Vec<(RelPath, BlobInfo)> =
        sel.kept.iter().map(|p| (p.location.clone(), sel.pkg_set.stored[&p.location].clone())).collect();
    finish_generated(
        ctx,
        repo,
        spec,
        Some(&src),
        md,
        metadata,
        packages,
        &[&sel.md_set, &sel.pkg_set],
        &token,
        &mut report,
        job_id,
        started,
    )
    .await?;
    Ok(report)
}
