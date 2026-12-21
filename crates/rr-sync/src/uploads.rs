//! Uploading packages into `rebuild` repositories (D1).

use std::path::PathBuf;

use rr_core::model::{Format, Strategy};
use rr_db::UploadRow;
use rr_pgp::Keyring;
use rr_rpm::vercmp::glob_match;
use rr_store::{BlobStore, Expect, IngestMode};
use serde::Serialize;
use tracing::info;

use crate::context::format_of;
use crate::report::SyncReport;
use crate::run::SyncOptions;
use crate::{Context, Result, SyncError, lock};

#[derive(Debug, Clone, Default, Serialize)]
pub struct UploadReport {
    pub added: Vec<String>,
    pub replaced: Vec<String>,
    pub unchanged: Vec<String>,
    pub removed: Vec<String>,
    pub sync: Option<SyncReport>,
}

async fn check_repo(ctx: &Context, name: &str) -> Result<(rr_db::RepositoryRow, rr_core::model::RepositorySpec)> {
    let (row, spec) = ctx.repository_spec(name).await?;
    if spec.strategy != Strategy::Rebuild || !spec.sources.iter().any(|s| s == "upload") {
        return Err(SyncError::Config(format!(
            "repository {name} does not accept uploads (needs strategy = \"rebuild\" and sources = [\"upload\"])"
        )));
    }
    if format_of(&row)? != Format::Rpm {
        return Err(SyncError::Config(format!("repository {name}: uploads of this format are not supported yet")));
    }
    Ok((row, spec))
}

/// Adds packages and creates a new snapshot.
pub async fn upload(
    ctx: &Context,
    repo: &str,
    files: &[PathBuf],
    actor: &str,
    replace: bool,
    opts: &SyncOptions,
) -> Result<UploadReport> {
    let (row, spec) = check_repo(ctx, repo).await?;
    let keyring =
        if spec.upload_gpg_keys.is_empty() { None } else { Some(Keyring::from_files(&spec.upload_gpg_keys)?) };
    let mut report = UploadReport::default();
    {
        let _data = lock::data_shared(&ctx.paths.root)?;
        let _repo = lock::repository(&ctx.paths.root, repo)?;
        let existing: std::collections::HashMap<String, UploadRow> =
            ctx.db.uploads(row.id).await?.into_iter().map(|u| (u.path.clone(), u)).collect();
        let mut rows = Vec::new();
        for f in files {
            let path = f.clone();
            let meta = tokio::task::spawn_blocking(move || {
                let file =
                    std::fs::File::open(&path).map_err(|e| SyncError::Other(format!("{}: {e}", path.display())))?;
                rr_rpm::header::read_package(std::io::BufReader::new(file))
                    .map_err(|e| SyncError::Config(format!("{}: {e}", path.display())))
            })
            .await
            .map_err(|e| SyncError::Other(e.to_string()))??;
            if let Some(ring) = &keyring {
                let sig = meta.header_signature.as_deref().ok_or_else(|| {
                    SyncError::Config(format!("{}: package is not signed, but upload_gpg_keys are set", f.display()))
                })?;
                ring.verify_detached(&meta.header_bytes, sig)
                    .map_err(|e| SyncError::Config(format!("{}: package signature: {e}", f.display())))?;
            }
            let info = ctx.store.ingest_file(f, &Expect::none(), IngestMode::Copy).await?;
            let rel = format!("Packages/{}", meta.file_name());
            match existing.get(&rel) {
                Some(e) if e.sha256 == info.sha256 => {
                    report.unchanged.push(rel);
                    continue;
                }
                Some(_) if !replace => {
                    return Err(SyncError::Config(format!(
                        "{rel} already exists with different content (use --replace to overwrite)"
                    )));
                }
                Some(_) => report.replaced.push(rel.clone()),
                None => report.added.push(rel.clone()),
            }
            rows.push(UploadRow {
                path: rel,
                sha256: info.sha256,
                size: info.size as i64,
                nevra: meta.nevra(),
                uploaded_at: rr_core::time::now(),
                uploaded_by: actor.to_string(),
            });
        }
        for r in &rows {
            ctx.db.put_upload(row.id, r).await?;
        }
        info!(
            "{repo}: {} added, {} replaced, {} unchanged",
            report.added.len(),
            report.replaced.len(),
            report.unchanged.len()
        );
    }
    if !report.added.is_empty() || !report.replaced.is_empty() {
        report.sync = Some(crate::run::sync_repository(ctx, repo, &SyncOptions { force: true, ..opts.clone() }).await?);
    }
    Ok(report)
}

/// Removes uploaded packages matching a path, NEVRA or name glob.
pub async fn remove(ctx: &Context, repo: &str, patterns: &[String], opts: &SyncOptions) -> Result<UploadReport> {
    let (row, _) = check_repo(ctx, repo).await?;
    let mut report = UploadReport::default();
    {
        let _data = lock::data_shared(&ctx.paths.root)?;
        let _repo = lock::repository(&ctx.paths.root, repo)?;
        for u in ctx.db.uploads(row.id).await? {
            let name = u.nevra.rsplitn(3, '-').nth(2).unwrap_or(&u.nevra).to_string();
            let hit = patterns
                .iter()
                .any(|p| *p == u.path || *p == u.nevra || glob_match(p, &name) || glob_match(p, &u.nevra));
            if hit {
                ctx.db.delete_upload(row.id, &u.path).await?;
                report.removed.push(u.path);
            }
        }
    }
    if report.removed.is_empty() {
        return Err(SyncError::Config(format!("no uploaded package in {repo} matches {patterns:?}")));
    }
    report.sync = Some(crate::run::sync_repository(ctx, repo, &SyncOptions { force: true, ..opts.clone() }).await?);
    Ok(report)
}
