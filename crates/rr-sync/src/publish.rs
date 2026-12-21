//! Publishing snapshots: hardlink trees + atomic symlink switch (concept §4.2).

use std::collections::HashSet;

use rr_core::RelPath;
use rr_db::{PublicationRow, SnapshotEntry};
use rr_store::tree::{TreeEntry, materialize, remove_symlink, switch_symlink};
use tracing::info;

use crate::{Context, Result, SyncError};

/// Files of the previously published snapshot that stay reachable in the new
/// tree, so clients in the middle of an update keep working: checksum-named
/// RPM metadata (`repodata/<sha>-*.xml.gz`) and APT `by-hash/` files.
fn retained(old: &[SnapshotEntry], new_paths: &HashSet<&str>) -> Vec<SnapshotEntry> {
    old.iter()
        .filter(|e| e.kind == "metadata")
        .filter(|e| {
            let p = e.path.as_str();
            let rpm = p.contains("repodata/") && !p.ends_with("repomd.xml") && !p.contains("repomd.xml.");
            rpm || p.contains("/by-hash/")
        })
        .filter(|e| !new_paths.contains(e.path.as_str()))
        .cloned()
        .collect()
}

/// Publishes `snapshot_id` at the publication. Idempotent.
pub async fn publish(ctx: &Context, publication: &PublicationRow, snapshot_id: i64) -> Result<()> {
    if publication.snapshot_id == Some(snapshot_id) && publication.tree.is_some() {
        let link = ctx.paths.public.join(&publication.path);
        if link.exists() {
            return Ok(());
        }
    }
    let snap = ctx.db.snapshot(snapshot_id).await?;
    if snap.repository_id != publication.repository_id {
        return Err(SyncError::Config(format!(
            "snapshot #{snapshot_id} does not belong to the repository of publication {}",
            publication.path
        )));
    }
    let entries = ctx.db.snapshot_entries(snapshot_id).await?;
    let paths: HashSet<&str> = entries.iter().map(|e| e.path.as_str()).collect();
    let mut tree_entries: Vec<TreeEntry> = Vec::with_capacity(entries.len());
    for e in &entries {
        tree_entries.push(TreeEntry {
            path: RelPath::new(&e.path).map_err(rr_store::StoreError::from)?,
            sha256: e.sha256.clone(),
        });
    }
    if let Some(old) = publication.snapshot_id.filter(|o| *o != snapshot_id) {
        let old_entries = ctx.db.snapshot_entries(old).await.unwrap_or_default();
        for e in retained(&old_entries, &paths) {
            tree_entries
                .push(TreeEntry { path: RelPath::new(&e.path).map_err(rr_store::StoreError::from)?, sha256: e.sha256 });
        }
    }
    let tree = format!("p{}-s{}-{}", publication.id, snapshot_id, rr_core::time::now());
    let tree_dir = ctx.paths.trees.join(&tree);
    let stats = materialize(ctx.store.as_ref(), &tree_dir, tree_entries).await?;
    switch_symlink(&ctx.paths.public.join(&publication.path), &tree_dir)?;
    ctx.db.set_publication_target(publication.id, snapshot_id, &tree).await?;
    info!(publication = %publication.path, snapshot = snapshot_id, files = stats.files, "published");
    Ok(())
}

/// Publishes the newest snapshot at every following publication of a repository.
pub async fn publish_latest(ctx: &Context, repository_id: i64) -> Result<Vec<String>> {
    let Some(latest) = ctx.db.latest_snapshot(repository_id).await? else { return Ok(Vec::new()) };
    let mut done = Vec::new();
    for p in ctx.db.publications(Some(repository_id)).await? {
        if p.follow_latest && p.snapshot_id != Some(latest.id) {
            publish(ctx, &p, latest.id).await?;
            done.push(p.path.clone());
        } else if p.follow_latest && !ctx.paths.public.join(&p.path).exists() {
            publish(ctx, &PublicationRow { snapshot_id: None, ..p.clone() }, latest.id).await?;
        }
    }
    Ok(done)
}

/// Removes a publication: symlink and database row. Its tree is removed by GC.
pub async fn unpublish(ctx: &Context, path: &str) -> Result<()> {
    remove_symlink(&ctx.paths.public.join(path))?;
    ctx.db.delete_publication(path).await?;
    info!(publication = path, "unpublished");
    Ok(())
}

/// Points publication `path` at a snapshot given as `#id`/`id` or as another
/// publication path (promotion). Returns the snapshot id.
pub async fn promote(ctx: &Context, path: &str, source: &str) -> Result<i64> {
    let target = ctx.db.publication(path).await?;
    let snapshot = match source.trim_start_matches('#').parse::<i64>() {
        Ok(id) => id,
        Err(_) => ctx
            .db
            .publication(source)
            .await?
            .snapshot_id
            .ok_or_else(|| SyncError::Config(format!("publication {source} has no snapshot yet")))?,
    };
    let snap = ctx.db.snapshot(snapshot).await?;
    if snap.repository_id != target.repository_id {
        return Err(SyncError::Config(format!(
            "snapshot #{snapshot} belongs to another repository than publication {path}"
        )));
    }
    let _lock = crate::lock::data_shared(&ctx.paths.root)?;
    publish(ctx, &target, snapshot).await?;
    Ok(snapshot)
}

/// Unpublishes all publications of a repository and deletes it.
pub async fn delete_repository(ctx: &Context, name: &str) -> Result<()> {
    let row = ctx.db.repository(name).await?;
    let _lock = crate::lock::repository(&ctx.paths.root, name)?;
    for p in ctx.db.publications(Some(row.id)).await? {
        unpublish(ctx, &p.path).await?;
    }
    ctx.db.delete_repository(name).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, kind: &str) -> SnapshotEntry {
        SnapshotEntry { path: path.into(), sha256: "x".into(), size: 1, kind: kind.into() }
    }

    #[test]
    fn retains_old_metadata_only() {
        let old = vec![
            e("repodata/repomd.xml", "metadata"),
            e("repodata/repomd.xml.asc", "metadata"),
            e("repodata/aaa-primary.xml.gz", "metadata"),
            e("repodata/same-other.xml.gz", "metadata"),
            e("Packages/a.rpm", "package"),
            e("dists/x/main/binary-amd64/by-hash/SHA256/abc", "metadata"),
            e("dists/x/InRelease", "metadata"),
        ];
        let new: HashSet<&str> = ["repodata/repomd.xml", "repodata/same-other.xml.gz"].into();
        let r: Vec<_> = retained(&old, &new).into_iter().map(|e| e.path).collect();
        assert_eq!(r, ["repodata/aaa-primary.xml.gz", "dists/x/main/binary-amd64/by-hash/SHA256/abc"]);
    }
}
