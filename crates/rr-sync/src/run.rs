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
        if spec.remotes.is_empty() {
            return Err(SyncError::Config(format!("repository {name} has no remote to sync from")));
        }
        let (remote_row, remote) = ctx.remote_spec(&spec.remotes[0]).await?;
        let transport =
            rr_fetch::build_transport(&remote, &ctx.config.sync, &ctx.paths.staging, ctx.master_key.as_ref()).await?;
        match (format_of(&row)?, spec.strategy) {
            (Format::Rpm, Strategy::Mirror) => {
                crate::rpm::sync_mirror(ctx, &row, &spec, &remote, transport, opts.force, opts.job_id).await
            }
            (Format::Rpm, Strategy::Prune) => {
                crate::rpm_prune::sync_prune(
                    ctx,
                    &row,
                    &spec,
                    remote_row.id,
                    &remote,
                    transport,
                    opts.force,
                    opts.job_id,
                )
                .await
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
