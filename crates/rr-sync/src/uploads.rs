//! Uploading packages into `rebuild` repositories (D1).

use std::path::PathBuf;

use rr_core::model::Format;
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

async fn check_repo(
    ctx: &Context,
    name: &str,
) -> Result<(rr_db::RepositoryRow, rr_core::model::RepositorySpec, Format)> {
    let (row, spec) = ctx.repository_spec(name).await?;
    if !spec.accepts_uploads() {
        return Err(SyncError::Config(format!(
            "repository {name} does not accept uploads (needs strategy hosted, or strategy rebuild with sources: [upload])"
        )));
    }
    let format = format_of(&row)?;
    if format == Format::Deb && !spec.upload_gpg_keys.is_empty() {
        return Err(SyncError::Config(format!(
            "repository {name}: upload_gpg_keys is not supported for APT repositories (.deb files carry no standard signature)"
        )));
    }
    Ok((row, spec, format))
}

/// Records whether `rel` is new, replaced or unchanged; returns false when unchanged.
fn classify(
    report: &mut UploadReport,
    existing: &std::collections::HashMap<String, UploadRow>,
    rel: &str,
    sha256: &str,
    replace: bool,
) -> Result<bool> {
    match existing.get(rel) {
        Some(e) if e.sha256 == sha256 => {
            report.unchanged.push(rel.to_string());
            Ok(false)
        }
        Some(_) if !replace => {
            Err(SyncError::Config(format!("{rel} already exists with different content (use --replace to overwrite)")))
        }
        Some(_) => {
            report.replaced.push(rel.to_string());
            Ok(true)
        }
        None => {
            report.added.push(rel.to_string());
            Ok(true)
        }
    }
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
    let (row, spec, format) = check_repo(ctx, repo).await?;
    let component = spec.apt.clone().unwrap_or_default().component().to_string();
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
            if format == Format::Deb {
                let path = f.clone();
                let comp = component.clone();
                let (rel, ident) = tokio::task::spawn_blocking(move || -> Result<(String, String)> {
                    let c = rr_deb::debfile::read_control_file(&path)
                        .map_err(|e| SyncError::Config(format!("{}: {e}", path.display())))?;
                    let rel = rr_deb::debfile::pool_path(&comp, &c)
                        .map_err(|e| SyncError::Config(format!("{}: {e}", path.display())))?;
                    let ident = format!(
                        "{}_{}_{}",
                        c.get("Package").unwrap_or_default(),
                        c.get("Version").unwrap_or_default(),
                        c.get("Architecture").unwrap_or_default()
                    );
                    Ok((rel, ident))
                })
                .await
                .map_err(|e| SyncError::Other(e.to_string()))??;
                let info = ctx.store.ingest_file(f, &Expect::none(), IngestMode::Copy).await?;
                if !classify(&mut report, &existing, &rel, &info.sha256, replace)? {
                    continue;
                }
                rows.push(UploadRow {
                    path: rel,
                    sha256: info.sha256,
                    size: info.size as i64,
                    nevra: ident,
                    uploaded_at: rr_core::time::now(),
                    uploaded_by: actor.to_string(),
                });
                continue;
            }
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
            if !classify(&mut report, &existing, &rel, &info.sha256, replace)? {
                continue;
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

/// Removes uploaded packages matching a path, or a glob for the file name,
/// the NEVRA (`name_version_arch` for APT) or the package name.
pub async fn remove(ctx: &Context, repo: &str, patterns: &[String], opts: &SyncOptions) -> Result<UploadReport> {
    let (row, _, format) = check_repo(ctx, repo).await?;
    let mut report = UploadReport::default();
    {
        let _data = lock::data_shared(&ctx.paths.root)?;
        let _repo = lock::repository(&ctx.paths.root, repo)?;
        for u in ctx.db.uploads(row.id).await? {
            let name = if format == Format::Deb {
                u.nevra.split('_').next().unwrap_or(&u.nevra).to_string()
            } else {
                u.nevra.rsplitn(3, '-').nth(2).unwrap_or(&u.nevra).to_string()
            };
            let file = u.path.rsplit('/').next().unwrap_or(&u.path);
            let hit = patterns.iter().any(|p| {
                *p == u.path || *p == u.nevra || glob_match(p, &name) || glob_match(p, &u.nevra) || glob_match(p, file)
            });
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
