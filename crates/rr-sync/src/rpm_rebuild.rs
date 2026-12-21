//! RPM strategy `rebuild`: metadata generated from the package headers of
//! the upstream selection and/or uploaded packages.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Arc;
use std::time::Instant;

use rr_core::model::RepositorySpec;
use rr_core::{Checksum, RelPath};
use rr_db::RepositoryRow;
use rr_rpm::compress::{Compression, limited_decoder, output_limit};
use rr_rpm::generate::{RepoPackage, write_filelists, write_other, write_primary};
use rr_rpm::header::PackageMeta;
use rr_rpm::prune::Nevra;
use rr_rpm::repomd::{RepoMd, RepoMdData};
use rr_store::{BlobInfo, BlobStore, Expect, IngestMode};
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::report::SyncReport;
use crate::rpm::fetch_upstream;
use crate::rpm_prune::{
    RemoteSource, Selection, extra_metadata, finish_generated, nevra_of, select, settings_token, skips_due,
};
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
    write_generated_as(ctx, data_type, &format!("{data_type}.xml"), comp, ts, f).await
}

/// Like [`write_generated`] with a file name (`comps.xml`, `modules.yaml`).
pub async fn write_generated_as<F>(
    ctx: &Context,
    data_type: &str,
    base: &str,
    comp: Compression,
    ts: u64,
    f: F,
) -> Result<RepoMdData>
where
    F: FnOnce(&mut dyn std::io::Write) -> std::io::Result<()> + Send + 'static,
{
    let tmp_dir = tempfile::tempdir_in(&ctx.paths.tmp).map_err(|e| SyncError::Other(e.to_string()))?;
    let dir = tmp_dir.path().to_path_buf();
    let t = data_type.to_string();
    let base = base.to_string();
    let d = tokio::task::spawn_blocking(move || rr_rpm::createrepo::write_md_file(&dir, &t, &base, comp, ts, f))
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
    srcs: Vec<RemoteSource<'_>>,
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

    // One selection per remote, in the order of `remotes` (earlier wins).
    let mut selections: Vec<(&RemoteSource<'_>, Selection)> = Vec::new();
    if !srcs.is_empty() {
        let mut ups = Vec::new();
        let mut any_due = false;
        let mut up_tokens = Vec::new();
        for src in &srcs {
            info!(upstream = %src.transport.describe(), "syncing {} (rebuild)", repo.name);
            let up = fetch_upstream(ctx, &src.transport, src.spec).await?;
            // The first remote's signature status is reported.
            if report.signature.is_none() {
                report.signature = up.signature.clone();
            }
            up_tokens.push(up.token.clone());
            any_due |= skips_due(ctx, src).await?.2;
            ups.push(up);
        }
        token = format!("{}|{token}", up_tokens.join("+"));
        let latest = ctx.db.latest_snapshot(repo.id).await?;
        if !force && latest.as_ref().and_then(|s| s.upstream_token.as_deref()) == Some(token.as_str()) && !any_due {
            info!("upstream unchanged since snapshot #{}", latest.as_ref().unwrap().id);
            report.published = crate::publish::publish_latest(ctx, repo.id).await?;
            report.duration_secs = started.elapsed().as_secs_f64();
            return Ok(report);
        }
        for (src, up) in srcs.iter().zip(ups) {
            let sel = select(ctx, spec, src, up, &mut report).await?;
            selections.push((src, sel));
        }
    } else {
        info!("rebuilding {} from {} uploaded packages", repo.name, uploads.len());
    }

    // The package set: uploads first, then each remote's selection. A
    // package (NEVRA) already present is not added again; a path already
    // taken by another package gets the remote's name as prefix.
    let mut packages: Vec<(RelPath, BlobInfo, u64)> = Vec::new();
    let mut taken_paths: HashSet<String> = HashSet::new();
    let mut taken_nevras: HashSet<Nevra> = HashSet::new();
    for u in &uploads {
        let info = BlobInfo { sha256: u.sha256.clone(), size: u.size as u64, existed: true, checksums: vec![] };
        taken_paths.insert(u.path.clone());
        packages.push((
            RelPath::new(&u.path).map_err(|e| SyncError::Other(e.to_string()))?,
            info,
            u.uploaded_at as u64,
        ));
    }
    let upload_paths: HashSet<String> = taken_paths.clone();
    let several = selections.len() > 1;
    for (src, sel) in &selections {
        let mut duplicates = 0usize;
        for p in &sel.kept {
            if upload_paths.contains(p.location.as_str()) {
                report.warnings.push(format!("{}: the uploaded package replaces the upstream one", p.location));
                continue;
            }
            if several && !taken_nevras.insert(nevra_of(p)) {
                duplicates += 1;
                continue;
            }
            let mut path = p.location.clone();
            if !taken_paths.insert(path.to_string()) {
                path = RelPath::new(&format!("{}/{}", src.spec.name, p.location))
                    .map_err(|e| SyncError::Other(e.to_string()))?;
                taken_paths.insert(path.to_string());
            }
            packages.push((path, sel.pkg_set.stored[&p.location].clone(), p.time_file));
        }
        if duplicates > 0 {
            info!("{}: {duplicates} packages already provided by an earlier remote", src.spec.name);
        }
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
    if !selections.is_empty() {
        md.tags = selections[0].1.up.repomd.tags.clone();
        let present: Arc<HashSet<Nevra>> = Arc::new(
            repo_pkgs
                .iter()
                .map(|p| {
                    let m = &p.meta;
                    Nevra::new(&m.name, &m.epoch.to_string(), &m.version, &m.release, &m.arch)
                })
                .collect(),
        );
        let extra = if let [(_, sel)] = selections.as_slice() {
            extra_metadata(ctx, sel, present, &mut report).await?
        } else {
            let sels: Vec<&Selection> = selections.iter().map(|(_, s)| s).collect();
            merged_metadata(ctx, &sels, present, now, &mut report).await?
        };
        for (d, b) in extra {
            md.data.push(d.clone());
            metadata.push((d, b));
        }
    }
    if packages.is_empty() {
        warn!("{} has no packages", repo.name);
    }
    let pkgs = packages.into_iter().map(|(p, b, _)| (p, b)).collect();
    let sets: Vec<&crate::fetch::FetchSet> = selections.iter().flat_map(|(_, s)| [&s.md_set, &s.pkg_set]).collect();
    let first = selections.first().map(|(src, _)| *src);
    finish_generated(ctx, repo, spec, first, md, metadata, pkgs, &sets, &token, &mut report, job_id, started).await?;
    Ok(report)
}

/// Reads a fetched metadata file, decompressed, into memory (comps,
/// modules: small).
async fn read_md(ctx: &Context, sel: &Selection, d: &RepoMdData) -> Result<Vec<u8>> {
    let blob = sel.md_set.stored.get(&d.location).ok_or_else(|| SyncError::Other("metadata not fetched".into()))?;
    let path = ctx.store.local_path(&blob.sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
    let (comp, limit, loc) =
        (Compression::from_path(d.location.as_str()), output_limit(blob.size, d.open_size), d.location.clone());
    tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        let io = |e: std::io::Error| SyncError::Upstream(format!("{loc}: {e}"));
        let mut r = limited_decoder(std::fs::File::open(&path).map_err(io)?, comp, limit).map_err(io)?;
        let mut v = Vec::new();
        r.read_to_end(&mut v).map_err(io)?;
        Ok(v)
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))?
}

/// Extra metadata of several remotes: updateinfo and comps merged, modules
/// concatenated (and pruned), any other type taken from the first remote
/// that has it.
async fn merged_metadata(
    ctx: &Context,
    sels: &[&Selection],
    present: Arc<HashSet<Nevra>>,
    ts: u64,
    report: &mut SyncReport,
) -> Result<Vec<(RepoMdData, BlobInfo)>> {
    let mut out = Vec::new();
    let of_type = |t: &str| -> Vec<(&Selection, &RepoMdData)> {
        sels.iter().filter_map(|s| s.md.iter().find(|d| d.data_type == t).map(|d| (*s, d))).collect()
    };
    let generated = |d: RepoMdData| {
        let b =
            BlobInfo { sha256: d.checksum.value.clone(), size: d.size.unwrap_or(0), existed: true, checksums: vec![] };
        (d, b)
    };

    // updateinfo: streamed, first advisory id wins.
    let ui = of_type("updateinfo");
    if !ui.is_empty() {
        let mut files = Vec::new();
        for (s, d) in &ui {
            let blob =
                s.md_set.stored.get(&d.location).ok_or_else(|| SyncError::Other("metadata not fetched".into()))?;
            let path = ctx.store.local_path(&blob.sha256).ok_or_else(|| SyncError::Other("no local pool".into()))?;
            files.push((path, Compression::from_path(d.location.as_str()), output_limit(blob.size, d.open_size)));
        }
        let p = present.clone();
        let d = write_generated(ctx, "updateinfo", Compression::Gz, ts, move |w| {
            let mut readers: Vec<Box<dyn std::io::BufRead>> = Vec::new();
            for (path, comp, limit) in &files {
                readers.push(limited_decoder(std::fs::File::open(path)?, *comp, *limit)?);
            }
            let (n, _) = rr_rpm::merge::merge_updateinfo(readers, w, &p).map_err(std::io::Error::other)?;
            tracing::info!("updateinfo: merged {n} advisories from {} remotes", files.len());
            Ok(())
        })
        .await?;
        out.push(generated(d));
    }

    // comps: plain and gzip-compressed, like createrepo_c -g.
    let mut comps = Vec::new();
    for (s, d) in of_type("group").into_iter().chain(of_type("group_gz")) {
        // Each remote once (group and group_gz hold the same document).
        if comps.iter().any(|(sel, _): &(&Selection, Vec<u8>)| std::ptr::eq(*sel, s)) {
            continue;
        }
        comps.push((s, read_md(ctx, s, d).await?));
    }
    if !comps.is_empty() {
        let docs: Arc<Vec<Vec<u8>>> = Arc::new(comps.into_iter().map(|(_, v)| v).collect());
        for (t, c) in [("group", Compression::None), ("group_gz", Compression::Gz)] {
            let docs = docs.clone();
            let d = write_generated_as(ctx, t, "comps.xml", c, ts, move |w| {
                rr_rpm::merge::merge_comps(&docs, w).map(|_| ()).map_err(std::io::Error::other)
            })
            .await?;
            out.push(generated(d));
        }
    }

    // modules.yaml: documents concatenated, then pruned to the packages present.
    let modules = of_type("modules");
    if !modules.is_empty() {
        let mut text = String::new();
        for (s, d) in &modules {
            let v = read_md(ctx, s, d).await?;
            text.push_str(&String::from_utf8_lossy(&v));
            if !text.ends_with('\n') {
                text.push('\n');
            }
        }
        let artifacts: HashSet<String> = present
            .iter()
            .map(|n| rr_rpm::modules::artifact_nevra(&n.name, &n.epoch, &n.version, &n.release, &n.arch))
            .collect();
        let (pruned, dropped) = rr_rpm::modules::prune_modules(&text, &artifacts);
        if dropped > 0 {
            info!("modules.yaml: dropped {dropped} module streams without packages");
        }
        let d = write_generated_as(ctx, "modules", "modules.yaml", Compression::Gz, ts, move |w| {
            w.write_all(pruned.as_bytes())
        })
        .await?;
        out.push(generated(d));
    }

    // Everything else: from the first remote that has it.
    let handled = ["primary", "filelists", "other", "updateinfo", "group", "group_gz", "modules"];
    let mut seen: HashSet<String> = HashSet::new();
    for s in sels {
        for d in &s.md {
            if handled.contains(&d.data_type.as_str()) || crate::rpm_prune::is_package_index(&d.data_type) {
                continue;
            }
            if !seen.insert(d.data_type.clone()) {
                report
                    .warnings
                    .push(format!("{}: taken from the first remote that has it, others ignored", d.data_type));
                continue;
            }
            let blob =
                s.md_set.stored.get(&d.location).ok_or_else(|| SyncError::Other("metadata not fetched".into()))?;
            out.push((d.clone(), blob.clone()));
        }
    }
    report.warnings.sort();
    report.warnings.dedup();
    Ok(out)
}
