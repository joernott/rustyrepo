//! Job queue and workers.
//!
//! Jobs are rows in the `job` table. The dispatcher starts queued jobs in
//! order, at most `sync.max_parallel_jobs` at a time and one per repository
//! (enforced by the database and by the repository file locks, so the CLI
//! and the daemon never run the same repository twice). Global jobs
//! (`gc`, `verify`) run alone. Cancelling a running job drops its future,
//! which aborts downloads and kills rsync subprocesses; nothing is
//! published until a snapshot is complete, so this is safe.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rr_core::logging::JobLogs;
use rr_db::{JobRow, JobState};
use rr_sync::Context;
use rr_sync::run::SyncOptions;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, error, info, warn};

use crate::{JobError, Result};

/// What a job does; stored as `kind` + `params` in the database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobSpec {
    Sync {
        #[serde(default)]
        force: bool,
    },
    /// Packages already stored in `files` (removed after the job).
    Upload {
        files: Vec<PathBuf>,
        #[serde(default)]
        replace: bool,
    },
    Remove {
        patterns: Vec<String>,
    },
    /// Garbage collection plus job log retention.
    Gc {
        #[serde(default)]
        dry_run: bool,
    },
    Verify,
}

impl JobSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Sync { .. } => "sync",
            Self::Upload { .. } => "upload",
            Self::Remove { .. } => "remove",
            Self::Gc { .. } => "gc",
            Self::Verify => "verify",
        }
    }

    fn is_global(&self) -> bool {
        matches!(self, Self::Gc { .. } | Self::Verify)
    }

    fn params(&self) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.remove("kind");
        }
        v
    }

    fn from_row(job: &JobRow) -> Result<Self> {
        let mut v = job.params.clone();
        if !v.is_object() {
            v = json!({});
        }
        v["kind"] = Value::String(job.kind.clone());
        serde_json::from_value(v).map_err(|e| JobError::Invalid(format!("job #{}: {e}", job.id)))
    }
}

struct Running {
    token: CancellationToken,
    global: bool,
    repository_id: Option<i64>,
}

struct Inner {
    ctx: Arc<Context>,
    logs: JobLogs,
    wake: Notify,
    running: Mutex<HashMap<i64, Running>>,
    stopping: CancellationToken,
    idle: Notify,
}

/// Handle to the job runner (cheap to clone).
#[derive(Clone)]
pub struct JobRunner {
    inner: Arc<Inner>,
}

impl JobRunner {
    pub fn new(ctx: Arc<Context>, logs: JobLogs) -> Self {
        Self {
            inner: Arc::new(Inner {
                ctx,
                logs,
                wake: Notify::new(),
                running: Mutex::new(HashMap::new()),
                stopping: CancellationToken::new(),
                idle: Notify::new(),
            }),
        }
    }

    pub fn context(&self) -> &Arc<Context> {
        &self.inner.ctx
    }

    pub fn logs(&self) -> &JobLogs {
        &self.inner.logs
    }

    /// Marks jobs left `running` by a stopped process as failed, unless
    /// their repository is locked (a CLI sync in another process).
    pub async fn recover(&self) -> Result<u64> {
        let ctx = &self.inner.ctx;
        let mut n = 0;
        for job in ctx
            .db
            .jobs(&rr_db::JobFilter { state: Some(JobState::Running), limit: Some(10_000), ..Default::default() })
            .await?
        {
            let free = match job.repository_id {
                Some(id) => {
                    let repo = ctx.db.repository_by_id(id).await?;
                    rr_sync::lock::repository(&ctx.paths.root, &repo.name).is_ok()
                }
                None => rr_sync::lock::data_exclusive(&ctx.paths.root).is_ok(),
            };
            if free {
                ctx.db.finish_job(job.id, JobState::Failed, &json!({}), Some("interrupted (process stopped)")).await?;
                self.inner.logs.append(job.id, "ERROR interrupted (process stopped)");
                n += 1;
            }
        }
        if n > 0 {
            warn!("{n} jobs were interrupted by a restart and marked as failed");
        }
        Ok(n)
    }

    /// Queues a job. A sync of a repository that already has a queued sync
    /// is not queued twice; the existing job id is returned.
    pub async fn submit(&self, spec: JobSpec, repository: Option<&str>, requested_by: &str) -> Result<i64> {
        let ctx = &self.inner.ctx;
        let repo_id = match repository {
            Some(name) => Some(ctx.db.repository(name).await?.id),
            None => None,
        };
        if spec.is_global() != repo_id.is_none() {
            return Err(JobError::Invalid(format!(
                "{} jobs {} a repository",
                spec.kind(),
                if spec.is_global() { "do not take" } else { "need" }
            )));
        }
        if let JobSpec::Sync { force } = &spec {
            for q in ctx.db.queued_jobs().await? {
                if q.kind == "sync" && q.repository_id == repo_id && (!force || q.params["force"] == json!(true)) {
                    return Ok(q.id);
                }
            }
        }
        let id = ctx.db.create_job(spec.kind(), repo_id, requested_by, &spec.params()).await?;
        info!(job_id = id, "queued {} job{}", spec.kind(), repository.map(|r| format!(" for {r}")).unwrap_or_default());
        self.inner.wake.notify_one();
        Ok(id)
    }

    /// Cancels a queued or running job. Returns false if it already finished.
    pub async fn cancel(&self, id: i64, by: &str) -> Result<bool> {
        let reason = format!("cancelled by {by}");
        if self.inner.ctx.db.cancel_queued_job(id, &reason).await? {
            return Ok(true);
        }
        let running = self.inner.running.lock().unwrap_or_else(|e| e.into_inner());
        match running.get(&id) {
            Some(r) => {
                r.token.cancel();
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn running_jobs(&self) -> Vec<i64> {
        self.inner.running.lock().unwrap_or_else(|e| e.into_inner()).keys().copied().collect()
    }

    /// Runs the dispatcher until [`JobRunner::shutdown`] is called.
    pub async fn run(&self) {
        let max = self.inner.ctx.config().sync.max_parallel_jobs.max(1);
        loop {
            if self.inner.stopping.is_cancelled() {
                return;
            }
            if let Err(e) = self.dispatch(max).await {
                error!("job dispatcher: {e}");
            }
            tokio::select! {
                _ = self.inner.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                _ = self.inner.stopping.cancelled() => return,
            }
        }
    }

    async fn dispatch(&self, max: usize) -> Result<()> {
        for job in self.inner.ctx.db.queued_jobs().await? {
            let spec = match JobSpec::from_row(&job) {
                Ok(s) => s,
                Err(e) => {
                    self.inner.ctx.db.finish_job(job.id, JobState::Failed, &json!({}), Some(&e.to_string())).await?;
                    continue;
                }
            };
            {
                let running = self.inner.running.lock().unwrap_or_else(|e| e.into_inner());
                if running.len() >= max || running.values().any(|r| r.global) {
                    return Ok(());
                }
                if spec.is_global() && !running.is_empty() {
                    // Global jobs wait for a quiet moment; later jobs wait too,
                    // so the global job is not starved.
                    return Ok(());
                }
                if job.repository_id.is_some() && running.values().any(|r| r.repository_id == job.repository_id) {
                    continue;
                }
            }
            // Registered before the database says "running": whoever sees that
            // state (cancel, shutdown) must find the job here.
            let token = CancellationToken::new();
            self.inner.running.lock().unwrap_or_else(|e| e.into_inner()).insert(
                job.id,
                Running { token: token.clone(), global: spec.is_global(), repository_id: job.repository_id },
            );
            // A shutdown either sees the entry above or is seen here.
            let started =
                if self.inner.stopping.is_cancelled() { Ok(false) } else { self.inner.ctx.db.start_job(job.id).await };
            match started {
                Ok(true) => {}
                // Not queued any more (e.g. cancelled just now), or stopping.
                Ok(false) => {
                    self.unregister(job.id);
                    continue;
                }
                Err(e) => {
                    self.unregister(job.id);
                    return Err(e.into());
                }
            }
            let this = self.clone();
            tokio::spawn(async move { this.execute(job, spec, token).await });
        }
        Ok(())
    }

    async fn execute(&self, job: JobRow, spec: JobSpec, token: CancellationToken) {
        let ctx = self.inner.ctx.clone();
        let repo = match job.repository_id {
            Some(id) => ctx.db.repository_by_id(id).await.ok().map(|r| r.name),
            None => None,
        };
        let span =
            tracing::info_span!("job", job_id = job.id, kind = spec.kind(), repo = repo.as_deref().unwrap_or("-"));
        let fut =
            run_job(ctx.clone(), job.id, spec.clone(), repo.clone(), job.requested_by.clone()).instrument(span.clone());
        let result = tokio::select! {
            r = fut => Some(r),
            _ = token.cancelled() => None,
        };
        let (state, stats, error) = match result {
            Some(Ok((state, stats))) => (state, stats, None),
            Some(Err(e)) => {
                span.in_scope(|| error!("{} failed: {e}", spec.kind()));
                (JobState::Failed, json!({}), Some(e))
            }
            None => {
                let why = if self.inner.stopping.is_cancelled() { "cancelled (daemon shutdown)" } else { "cancelled" };
                span.in_scope(|| warn!("{why}"));
                (JobState::Cancelled, json!({}), Some(why.to_string()))
            }
        };
        if let Err(e) = ctx.db.finish_job(job.id, state, &stats, error.as_deref()).await {
            error!(job_id = job.id, "recording job result: {e}");
        }
        if let JobSpec::Upload { files, .. } = &spec {
            for f in files {
                let _ = tokio::fs::remove_file(f).await;
            }
            if let Some(d) = files.first().and_then(|f| f.parent()) {
                let _ = tokio::fs::remove_dir(d).await;
            }
        }
        self.inner.logs.close(job.id);
        self.unregister(job.id);
        self.inner.wake.notify_one();
    }

    fn unregister(&self, id: i64) {
        let empty = {
            let mut running = self.inner.running.lock().unwrap_or_else(|e| e.into_inner());
            running.remove(&id);
            running.is_empty()
        };
        if empty {
            self.inner.idle.notify_waiters();
        }
    }

    /// Waits until no job is running (or `timeout` elapsed).
    pub async fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let idle = self.inner.idle.notified();
            if self.inner.running.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                return true;
            }
            if tokio::time::timeout_at(deadline, idle).await.is_err() {
                return false;
            }
        }
    }

    /// Stops dispatching; running jobs get `grace` to finish, then they are
    /// cancelled.
    pub async fn shutdown(&self, grace: Duration) {
        self.inner.stopping.cancel();
        if !self.wait_idle(grace).await {
            let running = self.running_jobs();
            warn!("cancelling {} running jobs", running.len());
            for r in self.inner.running.lock().unwrap_or_else(|e| e.into_inner()).values() {
                r.token.cancel();
            }
            self.wait_idle(Duration::from_secs(30)).await;
        }
    }
}

type JobResult = std::result::Result<(JobState, Value), String>;

async fn run_job(ctx: Arc<Context>, id: i64, spec: JobSpec, repo: Option<String>, actor: String) -> JobResult {
    let e = |e: rr_sync::SyncError| e.to_string();
    match spec {
        JobSpec::Sync { force } => {
            let repo = repo.ok_or("repository was deleted")?;
            let r = rr_sync::run::sync_repository(&ctx, &repo, &SyncOptions { force, job_id: Some(id) })
                .await
                .map_err(e)?;
            info!("{}", r.summary_line());
            for w in &r.warnings {
                warn!("{w}");
            }
            let state = if r.warnings.is_empty() { JobState::Succeeded } else { JobState::Warning };
            Ok((state, val(&r)))
        }
        JobSpec::Upload { files, replace } => {
            let repo = repo.ok_or("repository was deleted")?;
            let r = rr_sync::uploads::upload(
                &ctx,
                &repo,
                &files,
                &actor,
                replace,
                &SyncOptions { force: true, job_id: Some(id) },
            )
            .await
            .map_err(e)?;
            info!("{} added, {} replaced, {} unchanged", r.added.len(), r.replaced.len(), r.unchanged.len());
            let _ = ctx
                .db
                .audit(&actor, "upload", Some(&repo), None, &json!({"added": r.added, "replaced": r.replaced}))
                .await;
            let warn = r.sync.as_ref().is_some_and(|s| !s.warnings.is_empty());
            Ok((if warn { JobState::Warning } else { JobState::Succeeded }, val(&r)))
        }
        JobSpec::Remove { patterns } => {
            let repo = repo.ok_or("repository was deleted")?;
            let r = rr_sync::uploads::remove(&ctx, &repo, &patterns, &SyncOptions { force: true, job_id: Some(id) })
                .await
                .map_err(e)?;
            info!("{} removed", r.removed.len());
            let _ = ctx.db.audit(&actor, "remove", Some(&repo), None, &json!({"removed": r.removed})).await;
            Ok((JobState::Succeeded, val(&r)))
        }
        JobSpec::Gc { dry_run } => {
            let r = rr_sync::maint::gc(&ctx, Duration::from_secs(3600), dry_run).await.map_err(e)?;
            let verb = if dry_run { "would remove" } else { "removed" };
            info!(
                "gc: {verb} {} trees, {} of {} blobs ({} bytes), {} temp files; purged {} jobs",
                r.trees_removed,
                r.blobs.removed,
                r.blobs.total,
                r.blobs.bytes_removed,
                r.tmp_files_removed,
                r.jobs_purged
            );
            Ok((JobState::Succeeded, val(&r)))
        }
        JobSpec::Verify => {
            let r = rr_sync::maint::verify_pool(&ctx).await.map_err(e)?;
            let v = val(&r);
            let bad = v["corrupt"].as_array().is_some_and(|a| !a.is_empty())
                || v["missing"].as_array().is_some_and(|a| !a.is_empty());
            if bad {
                error!("pool verification found problems: {v}");
                return Ok((JobState::Failed, v));
            }
            Ok((JobState::Succeeded, v))
        }
    }
}

fn val<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_roundtrip() {
        for s in [
            JobSpec::Sync { force: true },
            JobSpec::Upload { files: vec!["/tmp/x.rpm".into()], replace: false },
            JobSpec::Remove { patterns: vec!["hello*".into()] },
            JobSpec::Gc { dry_run: false },
        ] {
            let row = JobRow {
                id: 1,
                kind: s.kind().into(),
                repository_id: None,
                state: JobState::Queued,
                requested_by: "t".into(),
                params: s.params(),
                stats: json!({}),
                error: None,
                created_at: 0,
                started_at: None,
                finished_at: None,
            };
            assert_eq!(JobSpec::from_row(&row).unwrap(), s);
        }
    }
}
