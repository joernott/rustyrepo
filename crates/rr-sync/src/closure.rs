//! Dependency closure report: which requirements of a repository snapshot
//! nothing in it or in its lookaside repositories satisfies (like
//! `dnf repoclosure --lookaside`). Works on the metadata stored in the
//! snapshot, so a pruned vendor repository is checked as clients see it.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use rr_deb::closure::DebPackage;
use rr_rpm::closure::DepPackage;
use rr_rpm::compress::{Compression, limited_decoder, output_limit};
use rr_rpm::{RepoMd, RepoMdData};
use rr_store::BlobStore as _;
use serde::Serialize;

use crate::{Context, Result, SyncError};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SnapshotRef {
    pub repository: String,
    pub snapshot: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Unresolved {
    pub package: String,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ClosureReport {
    pub repository: String,
    pub snapshot: i64,
    /// `rpm` or `deb`.
    pub format: String,
    pub lookaside: Vec<SnapshotRef>,
    /// Packages checked (only the newest of each name and architecture with
    /// `newest`).
    pub checked: u64,
    pub unresolved: Vec<Unresolved>,
}

/// A metadata file of a snapshot, readable from the pool.
struct MetaFile {
    path: String,
    local: PathBuf,
    size: u64,
    open_size: Option<u64>,
}

impl MetaFile {
    fn open(&self) -> Result<Box<dyn std::io::BufRead + '_>> {
        let f = std::fs::File::open(&self.local).map_err(|e| SyncError::Other(format!("{}: {e}", self.path)))?;
        limited_decoder(f, Compression::from_path(&self.path), output_limit(self.size, self.open_size))
            .map_err(|e| SyncError::Other(format!("{}: {e}", self.path)))
    }
}

enum Universe {
    Rpm { packages: Vec<DepPackage>, filelists: Vec<MetaFile> },
    Deb(Vec<DebPackage>),
}

/// Checks a snapshot (default: the latest) of `repository` against itself
/// and the latest snapshots of the `lookaside` repositories.
pub async fn closure(
    ctx: &Context,
    repository: &str,
    snapshot: Option<i64>,
    lookaside: &[String],
    newest: bool,
) -> Result<ClosureReport> {
    let repo = ctx.db.repository(repository).await?;
    let snap = match snapshot {
        Some(id) => {
            let s = ctx.db.snapshot(id).await?;
            if s.repository_id != repo.id {
                return Err(SyncError::Config(format!("snapshot #{id} does not belong to repository {repository}")));
            }
            id
        }
        None => latest(ctx, repo.id, repository).await?,
    };
    let mut refs = Vec::new();
    for name in lookaside {
        if name == repository || refs.iter().any(|r: &SnapshotRef| &r.repository == name) {
            continue;
        }
        let r = ctx.db.repository(name).await?;
        refs.push(SnapshotRef { repository: name.clone(), snapshot: latest(ctx, r.id, name).await? });
    }
    let main = load(ctx, snap).await?;
    let mut others = Vec::new();
    for r in &refs {
        others.push(load(ctx, r.snapshot).await?);
    }
    let (format, checked, unresolved) = tokio::task::spawn_blocking(move || check(main, others, newest))
        .await
        .map_err(|e| SyncError::Other(e.to_string()))??;
    Ok(ClosureReport {
        repository: repository.to_string(),
        snapshot: snap,
        format: format.into(),
        lookaside: refs,
        checked,
        unresolved,
    })
}

async fn latest(ctx: &Context, id: i64, name: &str) -> Result<i64> {
    ctx.db
        .latest_snapshot(id)
        .await?
        .map(|s| s.id)
        .ok_or_else(|| SyncError::Config(format!("repository {name} has no snapshot yet")))
}

fn check(main: Universe, others: Vec<Universe>, newest: bool) -> Result<(&'static str, u64, Vec<Unresolved>)> {
    let mismatch = || SyncError::Config("lookaside repositories must have the same format (rpm or deb)".into());
    match main {
        Universe::Rpm { packages, filelists } => {
            let mut extra_pkgs = Vec::new();
            let mut all_filelists = vec![filelists];
            for o in others {
                let Universe::Rpm { packages, filelists } = o else { return Err(mismatch()) };
                extra_pkgs.extend(packages);
                all_filelists.push(filelists);
            }
            let providers: Vec<&DepPackage> = packages.iter().chain(extra_pkgs.iter()).collect();
            let wanted = rr_rpm::closure::missing_files(&packages, &providers);
            let mut found = HashSet::new();
            for f in all_filelists.iter().flatten() {
                if found.len() == wanted.len() {
                    break;
                }
                found.extend(rr_rpm::closure::find_files(f.open()?, &wanted)?);
            }
            let c = rr_rpm::closure::closure(&packages, &providers, &found, newest);
            let un = c.unresolved.into_iter().map(|u| Unresolved { package: u.package, missing: u.missing }).collect();
            Ok(("rpm", c.checked, un))
        }
        Universe::Deb(packages) => {
            let mut extra = Vec::new();
            for o in others {
                let Universe::Deb(p) = o else { return Err(mismatch()) };
                extra.extend(p);
            }
            let providers: Vec<&DebPackage> = packages.iter().chain(extra.iter()).collect();
            let c = rr_deb::closure::closure(&packages, &providers, newest);
            let un = c.unresolved.into_iter().map(|u| Unresolved { package: u.package, missing: u.missing }).collect();
            Ok(("deb", c.checked, un))
        }
    }
}

/// Reads the package metadata of a snapshot.
async fn load(ctx: &Context, snapshot: i64) -> Result<Universe> {
    let entries = ctx.db.snapshot_entries(snapshot).await?;
    let by_path: BTreeMap<&str, (&str, u64)> =
        entries.iter().map(|e| (e.path.as_str(), (e.sha256.as_str(), e.size as u64))).collect();
    let file = |path: &str, open_size: Option<u64>| -> Result<MetaFile> {
        let (sha, size) = by_path
            .get(path)
            .ok_or_else(|| SyncError::Other(format!("snapshot #{snapshot}: {path} is not in the snapshot")))?;
        let local = ctx.store.local_path(sha).ok_or_else(|| SyncError::Other("no local pool".into()))?;
        Ok(MetaFile { path: path.to_string(), local, size: *size, open_size })
    };

    // rpm-md: every repodata/repomd.xml in the snapshot (usually one).
    let repomds: Vec<&str> = by_path
        .keys()
        .copied()
        .filter(|p| *p == "repodata/repomd.xml" || p.ends_with("/repodata/repomd.xml"))
        .collect();
    if !repomds.is_empty() {
        let mut primaries = Vec::new();
        let mut filelists = Vec::new();
        for r in repomds {
            let prefix = &r[..r.len() - "repodata/repomd.xml".len()];
            let md_file = file(r, None)?;
            let md = RepoMd::parse_bytes(
                &std::fs::read(&md_file.local).map_err(|e| SyncError::Other(format!("{r}: {e}")))?,
            )?;
            let data = |t: &str| -> Option<&RepoMdData> { md.get(t) };
            let p = data("primary").ok_or_else(|| SyncError::Other(format!("{r} lists no primary metadata")))?;
            primaries.push(file(&format!("{prefix}{}", p.location), p.open_size)?);
            if let Some(f) = data("filelists") {
                filelists.push(file(&format!("{prefix}{}", f.location), f.open_size)?);
            }
        }
        let packages = tokio::task::spawn_blocking(move || -> Result<Vec<DepPackage>> {
            let mut v = Vec::new();
            for p in &primaries {
                rr_rpm::closure::parse_primary(p.open()?, |pkg| {
                    v.push(pkg);
                    Ok(())
                })?;
            }
            Ok(v)
        })
        .await
        .map_err(|e| SyncError::Other(e.to_string()))??;
        return Ok(Universe::Rpm { packages, filelists });
    }

    // APT: one Packages file per binary-<arch> directory, preferring the
    // uncompressed one. Installer udebs are left out (as dose-debcheck does).
    let mut per_dir: BTreeMap<&str, &str> = BTreeMap::new();
    for p in by_path.keys().copied() {
        if !p.starts_with("dists/") || p.contains("/debian-installer/") {
            continue;
        }
        let Some((dir, name)) = p.rsplit_once('/') else { continue };
        if !dir.rsplit('/').next().is_some_and(|d| d.starts_with("binary-")) {
            continue;
        }
        let rank = |n: &str| {
            ["Packages", "Packages.xz", "Packages.gz", "Packages.zst", "Packages.bz2"].iter().position(|x| *x == n)
        };
        if let Some(r) = rank(name)
            && per_dir.get(dir).is_none_or(|cur| rank(cur.rsplit('/').next().unwrap_or("")) > Some(r))
        {
            per_dir.insert(dir, p);
        }
    }
    if per_dir.is_empty() {
        return Err(SyncError::Other(format!(
            "snapshot #{snapshot} has neither repodata/repomd.xml nor Packages files"
        )));
    }
    let files: Vec<MetaFile> = per_dir.values().map(|p| file(p, None)).collect::<Result<_>>()?;
    let packages = tokio::task::spawn_blocking(move || -> Result<Vec<DebPackage>> {
        let mut v = Vec::new();
        for f in &files {
            rr_deb::deb822::parse(f.open()?, |p| {
                if let Some(d) = DebPackage::from_paragraph(&p) {
                    v.push(d);
                }
                Ok(())
            })?;
        }
        Ok(v)
    })
    .await
    .map_err(|e| SyncError::Other(e.to_string()))??;
    Ok(Universe::Deb(packages))
}
