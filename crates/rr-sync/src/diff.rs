//! Differences between two snapshots in package terms.

use std::collections::BTreeMap;

use rr_db::SnapshotEntry;
use serde::Serialize;

use crate::report::SkippedPackage;
use crate::{Context, Result, SyncError};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageRef {
    pub name: String,
    pub arch: String,
    pub version: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Update {
    pub name: String,
    pub arch: String,
    pub from: Vec<String>,
    pub to: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SnapshotDiff {
    /// Older snapshot (`None`: compared with nothing).
    pub base: Option<i64>,
    pub target: i64,
    /// Name/architecture only in the target.
    pub added: Vec<PackageRef>,
    /// Name/architecture only in the base.
    pub removed: Vec<PackageRef>,
    /// Same name/architecture, different versions.
    pub updated: Vec<Update>,
    /// Packages the sync of the target skipped (inaccessible upstream).
    pub skipped: Vec<SkippedPackage>,
    /// Metadata and other files that changed (count).
    pub other_changed: usize,
}

/// Name, architecture and version from a package file name
/// (`name-version-release.arch.rpm`, `name_version_arch.deb`).
pub fn package_ident(path: &str) -> Option<(String, String, String)> {
    let file = path.rsplit('/').next()?;
    if let Some(stem) = file.strip_suffix(".rpm") {
        let (rest, arch) = stem.rsplit_once('.')?;
        let mut it = rest.rsplitn(3, '-');
        let (release, version, name) = (it.next()?, it.next()?, it.next()?);
        return Some((name.into(), arch.into(), format!("{version}-{release}")));
    }
    let stem = file.strip_suffix(".deb").or_else(|| file.strip_suffix(".udeb"))?;
    let mut it = stem.splitn(3, '_');
    let (name, version, arch) = (it.next()?, it.next()?, it.next()?);
    Some((name.into(), arch.into(), version.replace("%3a", ":").replace("%3A", ":")))
}

type Index = BTreeMap<(String, String), Vec<(String, String)>>;

fn index(entries: &[SnapshotEntry]) -> (Index, BTreeMap<&str, &str>) {
    let mut pkgs: Index = BTreeMap::new();
    let mut other = BTreeMap::new();
    for e in entries {
        match (e.kind == "package").then(|| package_ident(&e.path)).flatten() {
            Some((name, arch, version)) => pkgs.entry((name, arch)).or_default().push((version, e.path.clone())),
            None => {
                other.insert(e.path.as_str(), e.sha256.as_str());
            }
        }
    }
    for v in pkgs.values_mut() {
        v.sort();
        v.dedup_by(|a, b| a.0 == b.0);
    }
    (pkgs, other)
}

pub fn diff_entries(base: &[SnapshotEntry], target: &[SnapshotEntry]) -> SnapshotDiff {
    let (old, old_other) = index(base);
    let (new, new_other) = index(target);
    let mut d = SnapshotDiff::default();
    fn refs(k: &(String, String), v: &[(String, String)]) -> Vec<PackageRef> {
        v.iter()
            .map(|(version, path)| PackageRef {
                name: k.0.clone(),
                arch: k.1.clone(),
                version: version.clone(),
                path: path.clone(),
            })
            .collect()
    }
    for (k, v) in &new {
        match old.get(k) {
            None => d.added.extend(refs(k, v)),
            Some(o) => {
                let versions = |x: &[(String, String)]| x.iter().map(|(v, _)| v.clone()).collect::<Vec<_>>();
                if versions(o) != versions(v) {
                    d.updated.push(Update { name: k.0.clone(), arch: k.1.clone(), from: versions(o), to: versions(v) });
                }
            }
        }
    }
    for (k, v) in &old {
        if !new.contains_key(k) {
            d.removed.extend(refs(k, v));
        }
    }
    d.other_changed = new_other.iter().filter(|(p, s)| old_other.get(*p) != Some(*s)).count()
        + old_other.keys().filter(|p| !new_other.contains_key(*p)).count();
    d
}

/// Compares `target` with `base`, by default the previous snapshot of the
/// same repository.
pub async fn diff_snapshots(ctx: &Context, target: i64, base: Option<i64>) -> Result<SnapshotDiff> {
    let t = ctx.db.snapshot(target).await?;
    let base = match base {
        Some(b) => {
            let row = ctx.db.snapshot(b).await?;
            if row.repository_id != t.repository_id {
                return Err(SyncError::Config(format!(
                    "snapshots #{b} and #{target} belong to different repositories"
                )));
            }
            Some(b)
        }
        None => ctx.db.snapshots(t.repository_id).await?.into_iter().filter(|s| s.id < target).map(|s| s.id).max(),
    };
    let base_entries = match base {
        Some(b) => ctx.db.snapshot_entries(b).await?,
        None => Vec::new(),
    };
    let mut d = diff_entries(&base_entries, &ctx.db.snapshot_entries(target).await?);
    d.base = base;
    d.target = target;
    d.skipped = serde_json::from_value(t.summary.get("skipped").cloned().unwrap_or_default()).unwrap_or_default();
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, kind: &str, sha: &str) -> SnapshotEntry {
        SnapshotEntry { path: path.into(), sha256: sha.into(), size: 1, kind: kind.into() }
    }

    #[test]
    fn idents() {
        assert_eq!(
            package_ident("Packages/h/hello-world-1.2-3.el9.noarch.rpm"),
            Some(("hello-world".into(), "noarch".into(), "1.2-3.el9".into()))
        );
        assert_eq!(
            package_ident("pool/main/f/foo/foo_1%3a2.0-1_amd64.deb"),
            Some(("foo".into(), "amd64".into(), "1:2.0-1".into()))
        );
        assert_eq!(package_ident("repodata/repomd.xml"), None);
        assert_eq!(package_ident("x.rpm"), None);
    }

    #[test]
    fn diff() {
        let base = [
            e("P/hello-1.0-1.noarch.rpm", "package", "a"),
            e("P/gone-1-1.x86_64.rpm", "package", "b"),
            e("P/same-1-1.x86_64.rpm", "package", "c"),
            e("repodata/repomd.xml", "metadata", "m1"),
        ];
        let target = [
            e("P/hello-1.0-1.noarch.rpm", "package", "a"),
            e("P/hello-1.1-1.noarch.rpm", "package", "d"),
            e("P/same-1-1.x86_64.rpm", "package", "c"),
            e("P/new-2-1.aarch64.rpm", "package", "e"),
            e("repodata/repomd.xml", "metadata", "m2"),
        ];
        let d = diff_entries(&base, &target);
        assert_eq!(d.added.len(), 1);
        assert_eq!(d.added[0].name, "new");
        assert_eq!(d.removed.len(), 1);
        assert_eq!(d.removed[0].name, "gone");
        assert_eq!(d.updated.len(), 1);
        assert_eq!(d.updated[0].from, vec!["1.0-1"]);
        assert_eq!(d.updated[0].to, vec!["1.0-1", "1.1-1"]);
        assert_eq!(d.other_changed, 1);
    }
}
