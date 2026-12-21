//! RPM strategy `rebuild`: metadata generated from the package headers of
//! the upstream selection and/or uploaded packages.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use rr_core::model::RepositorySpec;
use rr_core::{Checksum, RelPath};
use rr_db::RepositoryRow;
use rr_rpm::compress::Compression;
use rr_rpm::generate::{RepoPackage, write_filelists, write_other, write_primary};
use rr_rpm::header::PackageMeta;
use rr_rpm::prune::Nevra;
use rr_rpm::repomd::{RepoMd, RepoMdData};
use rr_store::{BlobInfo, BlobStore, Expect, IngestMode};
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::report::SyncReport;
use crate::rpm::fetch_upstream;
use crate::rpm_prune::{RemoteSource, extra_metadata, finish_generated, nevra_of, select, settings_token, skips_due};
use crate::{Context, Result, SyncError};

/// Parsed header of a pool blob, from the cache or freshly read.
pub async fn package_meta(ctx: &Context, sha256: &str) -> Result<PackageMeta> {
    if let Some(z) = ctx.db.package_meta(sha256).await?
        && let Ok(json) = rr_rpm::compress::decompress(&z, Compression::Zstd)
        && let Ok(m) = serde_json::from_slice::<PackageMeta>(&json)
    {
        return Ok(m);
    }
    let path = ctx.store.local_path(sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
    let sha = sha256.to_string();
    let (meta, z) = tokio::task::spawn_blocking(move || -> Result<(PackageMeta, Vec<u8>)> {
        let f = std::fs::File::open(&path).map_err(|e| SyncError::Other(format!("{}: {e}", path.display())))?;
        let meta = rr_rpm::header::read_package(std::io::BufReader::new(f))
            .map_err(|e| SyncError::Upstream(format!("package {sha}: {e}")))?;
        let json = serde_json::to_vec(&meta).map_err(|e| SyncError::Other(e.to_string()))?;
        let z = rr_rpm::compress::compress(&json, Compression::Zstd).map_err(|e| SyncError::Other(e.to_string()))?;
        Ok((meta, z))
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    ctx.db.put_package_meta(sha256, "rpm", &z).await?;
    Ok(meta)
}

/// Headers for many blobs, read in parallel.
async fn metas(ctx: &Context, shas: Vec<String>) -> Result<HashMap<String, PackageMeta>> {
    let mut out = HashMap::new();
    let mut set = JoinSet::new();
    let parallel = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut it = shas.into_iter();
    loop {
        while set.len() < parallel {
            let Some(sha) = it.next() else { break };
            let ctx = ctx.clone();
            set.spawn(async move { package_meta(&ctx, &sha).await.map(|m| (sha, m)) });
        }
        match set.join_next().await {
            Some(r) => {
                let (sha, m) = r.map_err(|e| SyncError::Other(e.to_string()))??;
                out.insert(sha, m);
            }
            None => break,
        }
    }
    Ok(out)
}

/// Writes generated metadata into the pool.
pub async fn write_generated<F>(ctx: &Context, data_type: &str, comp: Compression, ts: u64, f: F) -> Result<RepoMdData>
where
    F: FnOnce(&mut dyn std::io::Write) -> std::io::Result<()> + Send + 'static,
{
    let tmp_dir = tempfile::tempdir_in(&ctx.paths.tmp).map_err(|e| SyncError::Other(e.to_string()))?;
    let dir = tmp_dir.path().to_path_buf();
    let t = data_type.to_string();
    let d = tokio::task::spawn_blocking(move || {
        rr_rpm::createrepo::write_md_file(&dir, &t, &format!("{t}.xml"), comp, ts, f)
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    let file = tmp_dir.path().join(d.location.as_str().trim_start_matches("repodata/"));
    let info = ctx.store.ingest_file(&file, &Expect::checksum(d.checksum.clone()), IngestMode::Hardlink).await?;
    debug_assert_eq!(info.sha256, d.checksum.value);
    Ok(d)
}

pub fn upload_token(uploads: &[rr_db::UploadRow]) -> String {
    let mut s = String::new();
    for u in uploads {
        s.push_str(&u.path);
        s.push(' ');
        s.push_str(&u.sha256);
        s.push('\n');
    }
    Checksum::of(rr_core::ChecksumAlgo::Sha256, s.as_bytes()).value[..16].to_string()
}

pub async fn sync_rebuild(
    ctx: &Context,
    repo: &RepositoryRow,
    spec: &RepositorySpec,
    src: Option<RemoteSource<'_>>,
    force: bool,
    job_id: Option<i64>,
) -> Result<SyncReport> {
    let started = Instant::now();
    let mut report = SyncReport { repository: repo.name.clone(), ..Default::default() };
    let key_fpr = match &spec.signing_key {
        Some(k) => ctx.db.signing_key(k).await?.fingerprint,
        None => String::new(),
    };
    let uploads = ctx.db.uploads(repo.id).await?;
    let mut token = format!("rebuild|{}|{}", settings_token(spec, &key_fpr), upload_token(&uploads));

    let mut selection = None;
    if let Some(src) = &src {
        info!(upstream = %src.transport.describe(), "syncing {} (rebuild)", repo.name);
        let up = fetch_upstream(ctx, &src.transport, src.spec).await?;
        report.signature = up.signature.clone();
        token = format!("{}|{token}", up.token);
        let (_, _, any_due) = skips_due(ctx, src).await?;
        let latest = ctx.db.latest_snapshot(repo.id).await?;
        if !force && latest.as_ref().and_then(|s| s.upstream_token.as_deref()) == Some(token.as_str()) && !any_due {
            info!("upstream unchanged since snapshot #{}", latest.as_ref().unwrap().id);
            report.published = crate::publish::publish_latest(ctx, repo.id).await?;
            report.duration_secs = started.elapsed().as_secs_f64();
            return Ok(report);
        }
        selection = Some(select(ctx, spec, src, up, &mut report).await?);
    } else {
        info!("rebuilding {} from {} uploaded packages", repo.name, uploads.len());
    }

    // The package set: upstream selection plus uploads (uploads win on path conflicts).
    let mut packages: Vec<(RelPath, BlobInfo, u64)> = Vec::new();
    let upload_paths: HashSet<&str> = uploads.iter().map(|u| u.path.as_str()).collect();
    if let Some(sel) = &selection {
        for p in &sel.kept {
            if upload_paths.contains(p.location.as_str()) {
                report.warnings.push(format!("{}: the uploaded package replaces the upstream one", p.location));
                continue;
            }
            packages.push((p.location.clone(), sel.pkg_set.stored[&p.location].clone(), p.time_file));
        }
    }
    for u in &uploads {
        let info = BlobInfo { sha256: u.sha256.clone(), size: u.size as u64, existed: true, checksums: vec![] };
        packages.push((
            RelPath::new(&u.path).map_err(|e| SyncError::Other(e.to_string()))?,
            info,
            u.uploaded_at as u64,
        ));
    }
    packages.sort_by(|a, b| a.0.cmp(&b.0));

    let shas: Vec<String> = packages.iter().map(|p| p.1.sha256.clone()).collect::<HashSet<_>>().into_iter().collect();
    let t0 = Instant::now();
    let meta = metas(ctx, shas).await?;
    info!("read {} package headers in {:.1}s", meta.len(), t0.elapsed().as_secs_f64());
    let repo_pkgs: Arc<Vec<RepoPackage>> = Arc::new(
        packages
            .iter()
            .map(|(path, info, time_file)| RepoPackage {
                meta: meta[&info.sha256].clone(),
                checksum: Checksum::sha256(&info.sha256).expect("pool id"),
                size: info.size,
                time_file: *time_file,
                location: path.to_string(),
            })
            .collect(),
    );

    let now = rr_core::time::now() as u64;
    let comp = Compression::Gz;
    let mut md = RepoMd { revision: Some(now.to_string()), tags: Vec::new(), data: Vec::new() };
    let mut metadata = Vec::new();
    for t in ["primary", "filelists", "other"] {
        let pk = repo_pkgs.clone();
        let d = write_generated(ctx, t, comp, now, move |w| {
            let refs: Vec<&RepoPackage> = pk.iter().collect();
            match t {
                "primary" => write_primary(w, &refs),
                "filelists" => write_filelists(w, &refs),
                _ => write_other(w, &refs),
            }
        })
        .await?;
        let b =
            BlobInfo { sha256: d.checksum.value.clone(), size: d.size.unwrap_or(0), existed: true, checksums: vec![] };
        md.data.push(d.clone());
        metadata.push((d, b));
    }
    if let Some(sel) = &selection {
        md.tags = sel.up.repomd.tags.clone();
        let present: Arc<HashSet<Nevra>> = Arc::new(
            repo_pkgs
                .iter()
                .map(|p| {
                    let m = &p.meta;
                    Nevra::new(&m.name, &m.epoch.to_string(), &m.version, &m.release, &m.arch)
                })
                .chain(sel.kept.iter().map(nevra_of))
                .collect(),
        );
        for (d, b) in extra_metadata(ctx, sel, present, &mut report).await? {
            md.data.push(d.clone());
            metadata.push((d, b));
        }
    }
    if packages.is_empty() {
        warn!("{} has no packages", repo.name);
    }
    let pkgs = packages.into_iter().map(|(p, b, _)| (p, b)).collect();
    let sets: Vec<&crate::fetch::FetchSet> = selection.iter().flat_map(|s| [&s.md_set, &s.pkg_set]).collect();
    finish_generated(ctx, repo, spec, src.as_ref(), md, metadata, pkgs, &sets, &token, &mut report, job_id, started)
        .await?;
    Ok(report)
}
