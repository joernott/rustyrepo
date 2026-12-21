//! Entry point for syncing a repository.

use rr_core::model::{Format, Strategy};
use tracing::Instrument;

use crate::context::format_of;
use crate::report::SyncReport;
use crate::{Context, Result, SyncError, lock};

#[derive(Debug, Clone, Default)]
pub struct SyncOptions {
    /// Rebuild the snapshot even if upstream did not change.
    pub force: bool,
    /// Job this sync runs as (for logs and snapshot linkage).
    pub job_id: Option<i64>,
}

pub async fn sync_repository(ctx: &Context, name: &str, opts: &SyncOptions) -> Result<SyncReport> {
    let span = match opts.job_id {
        Some(job_id) => tracing::info_span!("sync", job_id, repo = name),
        None => tracing::info_span!("sync", repo = name),
    };
    async move {
        let _data = lock::data_shared(&ctx.paths.root)?;
        let _repo = lock::repository(&ctx.paths.root, name)?;
        let (row, spec) = ctx.repository_spec(name).await?;
        let format = format_of(&row)?;
        if spec.remotes.is_empty() {
            return match (format, spec.strategy) {
                (Format::Rpm, Strategy::Rebuild | Strategy::Hosted) => {
                    crate::rpm_rebuild::sync_rebuild(ctx, &row, &spec, Vec::new(), opts.force, opts.job_id).await
                }
                (Format::Deb, Strategy::Rebuild | Strategy::Hosted) => {
                    crate::deb::sync_rebuild(ctx, &row, &spec, opts.job_id).await
                }
                _ => Err(SyncError::Config(format!("repository {name} has no remote to sync from"))),
            };
        }
        if (format, spec.strategy) == (Format::Rpm, Strategy::Rebuild) {
            // Rebuild may combine several remotes (in priority order).
            let mut specs = Vec::new();
            for name in &spec.remotes {
                specs.push(ctx.remote_spec(name).await?);
            }
            let mut srcs = Vec::new();
            for (row, remote) in &specs {
                let transport =
                    rr_fetch::build_transport(remote, &ctx.config().sync, &ctx.paths.staging, ctx.master_key.as_ref())
                        .await?;
                srcs.push(crate::rpm_prune::RemoteSource { id: row.id, spec: remote, transport });
            }
            return crate::rpm_rebuild::sync_rebuild(ctx, &row, &spec, srcs, opts.force, opts.job_id).await;
        }
        let (remote_row, remote) = ctx.remote_spec(&spec.remotes[0]).await?;
        let transport =
            rr_fetch::build_transport(&remote, &ctx.config().sync, &ctx.paths.staging, ctx.master_key.as_ref()).await?;
        let src = crate::rpm_prune::RemoteSource { id: remote_row.id, spec: &remote, transport };
        match (format, spec.strategy) {
            (Format::Rpm, Strategy::Mirror) => {
                crate::rpm::sync_mirror(ctx, &row, &spec, &remote, src.transport, opts.force, opts.job_id).await
            }
            (Format::Rpm, Strategy::Prune) => {
                crate::rpm_prune::sync_prune(ctx, &row, &spec, src, opts.force, opts.job_id).await
            }
            (Format::Deb, Strategy::Mirror) => {
                crate::deb::sync_mirror(ctx, &row, &spec, &remote, src.transport, opts.force, opts.job_id).await
            }
            (Format::Deb, Strategy::Prune) => {
                crate::deb::sync_prune(ctx, &row, &spec, src, opts.force, opts.job_id).await
            }
            (f, s) => Err(SyncError::Config(format!(
                "{} repositories with strategy {} are not supported yet",
                f.as_str(),
                s.as_str()
            ))),
        }
    }
    .instrument(span)
    .await
}
