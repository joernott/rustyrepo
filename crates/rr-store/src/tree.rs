//! Publication trees: hardlink farms pointing into the pool, published by
//! atomically switching a symlink.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use rr_core::RelPath;

use crate::{BlobStore, Result, StoreError};

/// One file of a tree.
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: RelPath,
    pub sha256: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TreeStats {
    pub files: u64,
    pub hardlinked: u64,
    pub copied: u64,
}

/// Creates `dir` (which must not exist yet) containing all `entries`.
/// Files are hardlinked from the pool; if that fails (other file system),
/// they are copied.
pub async fn materialize(store: &dyn BlobStore, dir: &Path, entries: Vec<TreeEntry>) -> Result<TreeStats> {
    if dir.exists() {
        return Err(StoreError::Other(format!("tree {} already exists", dir.display())));
    }
    let mut sources = Vec::with_capacity(entries.len());
    for e in entries {
        let src = store.local_path(&e.sha256).ok_or_else(|| StoreError::Other("store has no local paths".into()))?;
        sources.push((e.path, src));
    }
    let staging = dir.with_extension("partial");
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        if staging.exists() {
            std::fs::remove_dir_all(&staging).map_err(StoreError::io(&staging))?;
        }
        std::fs::create_dir_all(&staging).map_err(StoreError::io(&staging))?;
        let mut stats = TreeStats::default();
        let mut made: HashSet<PathBuf> = HashSet::new();
        for (rel, src) in sources {
            let dest = rel.under(&staging);
            if let Some(parent) = dest.parent()
                && made.insert(parent.to_path_buf())
            {
                std::fs::create_dir_all(parent).map_err(StoreError::io(parent))?;
            }
            if !src.exists() {
                return Err(StoreError::NotFound(src.display().to_string()));
            }
            match std::fs::hard_link(&src, &dest) {
                Ok(()) => stats.hardlinked += 1,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(StoreError::Other(format!("duplicate path {rel} in tree")));
                }
                Err(_) => {
                    std::fs::copy(&src, &dest).map_err(StoreError::io(&dest))?;
                    stats.copied += 1;
                }
            }
            stats.files += 1;
        }
        // Only a complete tree gets its final name.
        std::fs::rename(&staging, &dir).map_err(StoreError::io(&dir))?;
        Ok(stats)
    })
    .await
    .map_err(|e| StoreError::Other(e.to_string()))?
}

/// Removes a tree (the pool is not affected).
pub async fn remove_tree(dir: &Path) -> Result<()> {
    match tokio::fs::remove_dir_all(dir).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StoreError::Io { path: dir.to_path_buf(), source: e }),
    }
}

/// Points `link` at `target` atomically (create temp symlink + rename).
/// The symlink is relative, so the data directory can be moved or mounted
/// elsewhere (e.g. in a container).
pub fn switch_symlink(link: &Path, target: &Path) -> Result<()> {
    let parent = link.parent().ok_or_else(|| StoreError::Other("link has no parent".into()))?;
    std::fs::create_dir_all(parent).map_err(StoreError::io(parent))?;
    if let Ok(m) = std::fs::symlink_metadata(link)
        && !m.file_type().is_symlink()
    {
        return Err(StoreError::Other(format!(
            "{} exists and is not a symlink; refusing to replace it",
            link.display()
        )));
    }
    let rel = relative_path(parent, target);
    let name = link.file_name().and_then(|n| n.to_str()).unwrap_or("link");
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&rel, &tmp).map_err(StoreError::io(&tmp))?;
    #[cfg(not(unix))]
    return Err(StoreError::Other("symlinks need a Unix system".into()));
    std::fs::rename(&tmp, link).map_err(StoreError::io(link))?;
    Ok(())
}

/// Returns where `link` currently points (resolved to an absolute path).
pub fn read_symlink(link: &Path) -> Option<PathBuf> {
    let t = std::fs::read_link(link).ok()?;
    Some(if t.is_absolute() { t } else { normalize(&link.parent()?.join(t)) })
}

/// Removes a publication symlink.
pub fn remove_symlink(link: &Path) -> Result<()> {
    match std::fs::symlink_metadata(link) {
        Ok(m) if m.file_type().is_symlink() => std::fs::remove_file(link).map_err(StoreError::io(link)),
        Ok(_) => Err(StoreError::Other(format!("{} is not a symlink", link.display()))),
        Err(_) => Ok(()),
    }
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Relative path from directory `from` to `to`. Both should be absolute or
/// both relative to the same base.
pub fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from = normalize(from);
    let to = normalize(to);
    let f: Vec<_> = from.components().collect();
    let t: Vec<_> = to.components().collect();
    let common = f.iter().zip(&t).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &t[common..] {
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Expect, LocalStore};

    #[test]
    fn rel_paths() {
        assert_eq!(
            relative_path(Path::new("/d/public/rocky/9"), Path::new("/d/trees/abc")),
            PathBuf::from("../../../trees/abc")
        );
        assert_eq!(relative_path(Path::new("/a/b"), Path::new("/a/b/c")), PathBuf::from("c"));
    }

    #[tokio::test]
    async fn materialize_and_switch() {
        let d = tempfile::tempdir().unwrap();
        let store = LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap();
        let a = store.put_bytes(b"A", &Expect::none()).await.unwrap();
        let b = store.put_bytes(b"B", &Expect::none()).await.unwrap();
        let t1 = d.path().join("trees/1");
        let stats = materialize(
            &store,
            &t1,
            vec![
                TreeEntry { path: RelPath::new("repodata/repomd.xml").unwrap(), sha256: a.sha256.clone() },
                TreeEntry { path: RelPath::new("Packages/b.rpm").unwrap(), sha256: b.sha256.clone() },
            ],
        )
        .await
        .unwrap();
        assert_eq!(stats.files, 2);
        assert_eq!(stats.hardlinked, 2);

        let link = d.path().join("public/el9/os");
        switch_symlink(&link, &t1).unwrap();
        assert_eq!(std::fs::read(link.join("Packages/b.rpm")).unwrap(), b"B");
        assert_eq!(read_symlink(&link).unwrap(), t1);

        let t2 = d.path().join("trees/2");
        materialize(
            &store,
            &t2,
            vec![TreeEntry { path: RelPath::new("repodata/repomd.xml").unwrap(), sha256: b.sha256.clone() }],
        )
        .await
        .unwrap();
        switch_symlink(&link, &t2).unwrap();
        assert_eq!(std::fs::read(link.join("repodata/repomd.xml")).unwrap(), b"B");
        assert!(!link.join("Packages/b.rpm").exists());

        // Duplicate paths are an error and leave no tree behind.
        let t3 = d.path().join("trees/3");
        let e = TreeEntry { path: RelPath::new("x").unwrap(), sha256: a.sha256.clone() };
        assert!(materialize(&store, &t3, vec![e.clone(), e]).await.is_err());
        assert!(!t3.exists());

        // A real directory is never replaced by a symlink.
        let real = d.path().join("public/real");
        std::fs::create_dir_all(&real).unwrap();
        assert!(switch_symlink(&real, &t1).is_err());
    }

    /// Readers that keep resolving the link while it is switched always see
    /// a complete tree: either the old or the new one, never a mixture.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_readers_never_see_partial_tree() {
        let d = tempfile::tempdir().unwrap();
        let store = LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap();
        let link = d.path().join("public/repo");
        let mut trees = Vec::new();
        for generation in 0..20u32 {
            let mut entries = Vec::new();
            for f in 0..20u32 {
                let info = store.put_bytes(format!("{generation}").as_bytes(), &Expect::none()).await.unwrap();
                entries.push(TreeEntry { path: RelPath::new(&format!("d/f{f}")).unwrap(), sha256: info.sha256 });
            }
            let t = d.path().join(format!("trees/{generation}"));
            materialize(&store, &t, entries).await.unwrap();
            trees.push(t);
        }
        switch_symlink(&link, &trees[0]).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..3 {
            let link = link.clone();
            let stop = stop.clone();
            readers.push(std::thread::spawn(move || {
                let mut checks = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    // Resolve once, then read all files through the resolved tree,
                    // like a client that fetched the index from one generation.
                    let tree = std::fs::canonicalize(&link).unwrap();
                    let first = std::fs::read(tree.join("d/f0")).unwrap();
                    for f in 1..20 {
                        assert_eq!(std::fs::read(tree.join(format!("d/f{f}"))).unwrap(), first);
                    }
                    checks += 1;
                }
                checks
            }));
        }
        for t in &trees[1..] {
            switch_symlink(&link, t).unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for r in readers {
            assert!(r.join().unwrap() > 0);
        }
    }
}
