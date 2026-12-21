//! Implementations of the CLI commands.

use std::process::ExitCode;

use anyhow::{Context as _, Result, anyhow, bail};
use rr_core::logging::JobLogs;
use rr_core::model::ApplyFile;
use rr_core::time::to_rfc3339;
use rr_db::{JobFilter, JobState};
use rr_sync::Context;
use rr_sync::report::human_bytes;
use rr_sync::run::{SyncOptions, sync_repository};
use serde::Serialize;

use crate::cli::*;

pub struct Output {
    pub json: bool,
}

impl Output {
    fn print<T: Serialize>(&self, value: &T, table: impl FnOnce()) {
        if self.json {
            println!("{}", serde_json::to_string_pretty(value).unwrap_or_default());
        } else {
            table();
        }
    }
}

/// Prints rows as an aligned table.
pub fn table(headers: &[&str], rows: Vec<Vec<String>>) {
    let mut w: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for r in &rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let line = |cells: Vec<String>| {
        let s: Vec<String> = cells.iter().enumerate().map(|(i, c)| format!("{c:<width$}", width = w[i])).collect();
        println!("{}", s.join("  ").trim_end());
    };
    line(headers.iter().map(|s| s.to_string()).collect());
    for r in rows {
        line(r);
    }
}

pub async fn dispatch(ctx: &Context, cmd: Command, out: &Output, logs: &JobLogs) -> Result<ExitCode> {
    match cmd {
        Command::Apply(a) => apply(ctx, a, out).await?,
        Command::Export => {
            let f = rr_sync::apply::export(ctx).await?;
            print!("{}", toml::to_string_pretty(&f)?);
        }
        Command::Remote { command } => remote(ctx, command, out).await?,
        Command::Repo { command } => repo(ctx, command, out).await?,
        Command::Key { command } => key(ctx, command, out).await?,
        Command::Upload { repo, files, replace } => {
            let name = repo.clone();
            return upload_job(ctx, &name, "upload", out, logs, |ctx, job| {
                let o = SyncOptions { force: true, job_id: Some(job) };
                Box::pin(async move { rr_sync::uploads::upload(ctx, &repo, &files, "cli", replace, &o).await })
            })
            .await;
        }
        Command::Remove { repo, patterns } => {
            let name = repo.clone();
            return upload_job(ctx, &name, "remove", out, logs, |ctx, job| {
                let o = SyncOptions { force: true, job_id: Some(job) };
                Box::pin(async move { rr_sync::uploads::remove(ctx, &repo, &patterns, &o).await })
            })
            .await;
        }
        Command::Sync(a) => return sync(ctx, a, out, logs).await,
        Command::Snapshot { command } => snapshot(ctx, command, out).await?,
        Command::Publication { command: PublicationCommand::List } => publications(ctx, out).await?,
        Command::Publish { path, source } => {
            let snapshot = rr_sync::publish::promote(ctx, &path, &source).await?;
            ctx.db
                .audit("cli", "publish", Some(&path), Some("cli"), &serde_json::json!({"snapshot": snapshot}))
                .await?;
            println!("published snapshot #{snapshot} at {path}");
        }
        Command::Unpublish { path } => {
            rr_sync::publish::unpublish(ctx, &path).await?;
            ctx.db.audit("cli", "unpublish", Some(&path), Some("cli"), &serde_json::json!({})).await?;
            println!("unpublished {path}");
        }
        Command::Gc(a) => {
            let grace = rr_core::time::parse_duration(&a.grace).ok_or_else(|| anyhow!("invalid --grace"))?;
            let r = rr_sync::maint::gc(ctx, grace, a.dry_run).await?;
            out.print(&r, || {
                let verb = if a.dry_run { "would remove" } else { "removed" };
                println!(
                    "{verb} {} trees, {} of {} blobs ({}), {} temp files; purged {} jobs",
                    r.trees_removed,
                    r.blobs.removed,
                    r.blobs.total,
                    human_bytes(r.blobs.bytes_removed),
                    r.tmp_files_removed,
                    r.jobs_purged
                );
            });
        }
        Command::Import(a) => {
            let mode = if a.link { rr_store::IngestMode::Hardlink } else { rr_store::IngestMode::Copy };
            let r = rr_sync::maint::import_tree(ctx, &a.dir, mode).await?;
            out.print(&r, || {
                println!("imported {} files ({}), {} new in the pool", r.files, human_bytes(r.bytes), r.new_blobs)
            });
        }
        Command::Verify => {
            let r = rr_sync::maint::verify_pool(ctx).await?;
            out.print(&r, || {
                println!("checked {} blobs ({}), {} corrupt", r.checked, human_bytes(r.bytes), r.corrupt.len());
                for c in &r.corrupt {
                    println!("  corrupt: {c}");
                }
            });
            if !r.corrupt.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Job { command } => job(ctx, command, out, logs).await?,
        Command::Status => {
            let running = ctx.db.jobs(&JobFilter { state: Some(JobState::Running), ..Default::default() }).await?;
            let queued = ctx.db.queued_jobs().await?;
            out.print(&serde_json::json!({"running": running, "queued": queued}), || {
                println!("{} jobs running, {} queued", running.len(), queued.len());
                for j in running.iter().chain(queued.iter()) {
                    println!("  #{} {} {} (by {})", j.id, j.kind, j.state.as_str(), j.requested_by);
                }
            });
        }
        Command::Token { command } => token(ctx, command, out).await?,
        Command::ContentUser { command } => content_user(ctx, command, out).await?,
        Command::Init
        | Command::Config { .. }
        | Command::Version
        | Command::Createrepo(_)
        | Command::Serve
        | Command::Health => {
            unreachable!("handled earlier")
        }
    }
    Ok(ExitCode::SUCCESS)
}

async fn key(ctx: &Context, cmd: KeyCommand, out: &Output) -> Result<()> {
    let show = |k: &rr_db::SigningKeyRow| {
        println!("{}: {} ({})", k.name, k.fingerprint, if k.external_command.is_some() { "external" } else { "local" })
    };
    match cmd {
        KeyCommand::List => {
            let keys = ctx.db.signing_keys().await?;
            out.print(&keys, || {
                table(
                    &["NAME", "FINGERPRINT", "TYPE", "CREATED"],
                    keys.iter()
                        .map(|k| {
                            vec![
                                k.name.clone(),
                                k.fingerprint.clone(),
                                if k.external_command.is_some() { "external" } else { "local" }.into(),
                                rr_core::time::to_rfc3339(k.created_at),
                            ]
                        })
                        .collect(),
                )
            });
        }
        KeyCommand::Generate { name, uid, algo } => {
            let k = rr_sync::keys::generate(ctx, &name, &uid, algo).await?;
            ctx.db
                .audit(
                    "cli",
                    "key.generate",
                    Some(&name),
                    Some("cli"),
                    &serde_json::json!({"fingerprint": k.fingerprint}),
                )
                .await?;
            out.print(&k, || show(&k));
        }
        KeyCommand::Import { name, file } => {
            let text = if file.as_os_str() == "-" {
                std::io::read_to_string(std::io::stdin())?
            } else {
                std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?
            };
            let k = rr_sync::keys::import(ctx, &name, &text).await?;
            ctx.db
                .audit(
                    "cli",
                    "key.import",
                    Some(&name),
                    Some("cli"),
                    &serde_json::json!({"fingerprint": k.fingerprint}),
                )
                .await?;
            out.print(&k, || show(&k));
        }
        KeyCommand::AddExternal { name, public_key, command } => {
            let text =
                std::fs::read_to_string(&public_key).with_context(|| format!("reading {}", public_key.display()))?;
            let k = rr_sync::keys::add_external(ctx, &name, &text, &command).await?;
            ctx.db
                .audit(
                    "cli",
                    "key.add-external",
                    Some(&name),
                    Some("cli"),
                    &serde_json::json!({"fingerprint": k.fingerprint}),
                )
                .await?;
            out.print(&k, || show(&k));
        }
        KeyCommand::Export { name } => print!("{}", ctx.db.signing_key(&name).await?.public_key),
        KeyCommand::Delete { name } => {
            rr_sync::keys::delete(ctx, &name).await?;
            ctx.db.audit("cli", "key.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted signing key {name}");
        }
    }
    Ok(())
}

type UploadFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = rr_sync::Result<rr_sync::uploads::UploadReport>> + 'a>>;

/// Runs an upload or remove as a job with its own log.
async fn upload_job<'a>(
    ctx: &'a Context,
    repo: &str,
    kind: &str,
    out: &Output,
    logs: &JobLogs,
    f: impl FnOnce(&'a Context, i64) -> UploadFuture<'a>,
) -> Result<ExitCode> {
    let row = ctx.db.repository(repo).await?;
    let job = ctx.db.create_job(kind, Some(row.id), "cli", &serde_json::json!({})).await?;
    if !ctx.db.start_job(job).await? {
        ctx.db.finish_job(job, JobState::Cancelled, &serde_json::json!({}), Some("already running")).await?;
        bail!("{repo}: another job is running");
    }
    let span = tracing::info_span!("job", job_id = job, repo);
    let res = tracing::Instrument::instrument(f(ctx, job), span).await;
    let code = match res {
        Ok(r) => {
            let warn = r.sync.as_ref().is_some_and(|s| !s.warnings.is_empty());
            ctx.db
                .finish_job(
                    job,
                    if warn { JobState::Warning } else { JobState::Succeeded },
                    &serde_json::to_value(&r)?,
                    None,
                )
                .await?;
            ctx.db
                .audit(
                    "cli",
                    kind,
                    Some(repo),
                    Some("cli"),
                    &serde_json::json!({"added": r.added, "replaced": r.replaced, "removed": r.removed}),
                )
                .await?;
            out.print(&r, || {
                for (what, list) in [
                    ("added", &r.added),
                    ("replaced", &r.replaced),
                    ("unchanged", &r.unchanged),
                    ("removed", &r.removed),
                ] {
                    for p in list {
                        println!("{what:<9} {p}");
                    }
                }
                if let Some(s) = &r.sync {
                    println!("{}", s.summary_line());
                }
            });
            ExitCode::SUCCESS
        }
        Err(e) => {
            logs.append(job, &format!("ERROR {kind} failed: {e}"));
            ctx.db.finish_job(job, JobState::Failed, &serde_json::json!({}), Some(&e.to_string())).await?;
            eprintln!("{repo}: {kind} failed: {e}");
            ExitCode::FAILURE
        }
    };
    logs.close(job);
    Ok(code)
}

async fn apply(ctx: &Context, a: ApplyArgs, out: &Output) -> Result<()> {
    let text = std::fs::read_to_string(&a.file).with_context(|| format!("reading {}", a.file.display()))?;
    let file = ApplyFile::parse(&text).map_err(|e| anyhow!("{}: {e}", a.file.display()))?;
    let r = rr_sync::apply::apply(ctx, &file, a.dry_run).await?;
    out.print(&r, || {
        for c in &r.changes {
            println!("{:<10} {:<11} {}", format!("{:?}", c.action).to_lowercase(), c.kind, c.name);
        }
        let prefix = if a.dry_run { "dry run: " } else { "" };
        println!("{prefix}{} changes", r.changed());
    });
    Ok(())
}

async fn remote(ctx: &Context, cmd: RemoteCommand, out: &Output) -> Result<()> {
    match cmd {
        RemoteCommand::List => {
            let mut specs = Vec::new();
            for r in ctx.db.remotes().await? {
                let (_, s) = ctx.remote_spec(&r.name).await?;
                specs.push(s.redacted());
            }
            out.print(&specs, || {
                table(
                    &["NAME", "TYPE", "URL", "AUTH", "SIGNED"],
                    specs
                        .iter()
                        .map(|s| {
                            vec![
                                s.name.clone(),
                                s.format.as_str().into(),
                                rr_fetch::redact_url(&s.url),
                                s.auth.as_ref().map(|_| "yes").unwrap_or("-").into(),
                                if s.gpg_keys.is_empty() { "-".into() } else { "verified".into() },
                            ]
                        })
                        .collect(),
                )
            });
        }
        RemoteCommand::Show { name } => {
            let (_, s) = ctx.remote_spec(&name).await?;
            let s = s.redacted();
            out.print(&s, || print!("{}", toml::to_string_pretty(&s).unwrap_or_default()));
            let skips = ctx.db.skip_entries(ctx.db.remote(&name).await?.id).await?;
            if !out.json && !skips.is_empty() {
                println!("\n{} inaccessible packages are skipped (see `rustyrepo remote skips {name}`)", skips.len());
            }
        }
        RemoteCommand::Skips { name } => {
            let skips = ctx.db.skip_entries(ctx.db.remote(&name).await?.id).await?;
            out.print(&skips, || {
                table(
                    &["PATH", "REASON", "FIRST SEEN", "LAST CHECKED"],
                    skips
                        .iter()
                        .map(|s| {
                            vec![
                                s.path.clone(),
                                match s.status {
                                    Some(c) => format!("HTTP {c} {}", s.reason),
                                    None => s.reason.clone(),
                                },
                                to_rfc3339(s.first_seen),
                                to_rfc3339(s.last_checked),
                            ]
                        })
                        .collect(),
                )
            });
        }
        RemoteCommand::Recheck { name } => {
            let n = ctx.db.expire_skips(ctx.db.remote(&name).await?.id).await?;
            println!("{n} skipped packages will be requested again at the next sync of {name}");
        }
        RemoteCommand::Delete { name } => {
            ctx.db.delete_remote(&name).await?;
            ctx.db.audit("cli", "remote.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted remote {name}");
        }
    }
    Ok(())
}

async fn repo(ctx: &Context, cmd: RepoCommand, out: &Output) -> Result<()> {
    match cmd {
        RepoCommand::List => {
            let mut rows = Vec::new();
            let mut json = Vec::new();
            for r in ctx.db.repositories().await? {
                let latest = ctx.db.latest_snapshot(r.id).await?;
                let last_job = ctx
                    .db
                    .jobs(&JobFilter { repository_id: Some(r.id), limit: Some(1), ..Default::default() })
                    .await?
                    .into_iter()
                    .next();
                rows.push(vec![
                    r.name.clone(),
                    r.format.clone(),
                    r.strategy.clone(),
                    latest.as_ref().map(|s| format!("#{}", s.id)).unwrap_or("-".into()),
                    latest.as_ref().map(|s| s.file_count.to_string()).unwrap_or("-".into()),
                    latest.as_ref().map(|s| human_bytes(s.total_size as u64)).unwrap_or("-".into()),
                    last_job
                        .as_ref()
                        .map(|j| format!("{} {}", j.state.as_str(), to_rfc3339(j.finished_at.unwrap_or(j.created_at))))
                        .unwrap_or("-".into()),
                ]);
                json.push(serde_json::json!({"repository": r, "latest_snapshot": latest, "last_job": last_job}));
            }
            out.print(&json, || table(&["NAME", "TYPE", "STRATEGY", "SNAPSHOT", "FILES", "SIZE", "LAST SYNC"], rows));
        }
        RepoCommand::Uploads { name } => {
            let row = ctx.db.repository(&name).await?;
            let ups = ctx.db.uploads(row.id).await?;
            out.print(&ups, || {
                table(
                    &["PATH", "NEVRA", "SIZE", "UPLOADED", "BY"],
                    ups.iter()
                        .map(|u| {
                            vec![
                                u.path.clone(),
                                u.nevra.clone(),
                                human_bytes(u.size as u64),
                                to_rfc3339(u.uploaded_at),
                                u.uploaded_by.clone(),
                            ]
                        })
                        .collect(),
                )
            });
        }
        RepoCommand::Show { name } => {
            let (row, spec) = ctx.repository_spec(&name).await?;
            let pubs = ctx.db.publications(Some(row.id)).await?;
            out.print(&serde_json::json!({"spec": spec, "publications": pubs}), || {
                print!("{}", toml::to_string_pretty(&spec).unwrap_or_default());
                println!();
                for p in &pubs {
                    println!(
                        "publication {:<40} snapshot {}",
                        p.path,
                        p.snapshot_id.map(|s| format!("#{s}")).unwrap_or("-".into())
                    );
                }
            });
        }
        RepoCommand::Delete { name } => {
            rr_sync::publish::delete_repository(ctx, &name).await?;
            ctx.db.audit("cli", "repository.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted repository {name} (run `rustyrepo gc` to free space)");
        }
    }
    Ok(())
}

async fn sync(ctx: &Context, a: SyncArgs, out: &Output, logs: &JobLogs) -> Result<ExitCode> {
    let names: Vec<String> = if a.all {
        let mut v = Vec::new();
        for r in ctx.db.repositories().await? {
            if rr_sync::context::repo_spec(&r).map(|s| !s.remotes.is_empty()).unwrap_or(false) {
                v.push(r.name);
            }
        }
        v
    } else {
        a.repos.clone()
    };
    if names.is_empty() {
        bail!("name at least one repository, or use --all");
    }
    let mut failed = 0;
    let mut reports = Vec::new();
    for name in names {
        let row = ctx.db.repository(&name).await?;
        // A crashed earlier run may have left its job "running".
        if let Ok(l) = rr_sync::lock::repository(&ctx.paths.root, &name) {
            ctx.db.fail_stale_jobs(row.id).await?;
            drop(l);
        }
        let job = ctx.db.create_job("sync", Some(row.id), "cli", &serde_json::json!({"force": a.force})).await?;
        if !ctx.db.start_job(job).await? {
            ctx.db.finish_job(job, JobState::Cancelled, &serde_json::json!({}), Some("already running")).await?;
            eprintln!("{name}: a sync is already running");
            failed += 1;
            continue;
        }
        let res = sync_repository(ctx, &name, &SyncOptions { force: a.force, job_id: Some(job) }).await;
        match res {
            Ok(r) => {
                let state = if r.warnings.is_empty() { JobState::Succeeded } else { JobState::Warning };
                ctx.db.finish_job(job, state, &serde_json::to_value(&r)?, None).await?;
                if !out.json {
                    println!("{}", r.summary_line());
                    for w in &r.warnings {
                        println!("  warning: {w}");
                    }
                }
                reports.push(serde_json::to_value(&r)?);
            }
            Err(e) => {
                tracing::error!(job_id = job, "sync of {name} failed: {e}");
                logs.append(job, &format!("ERROR sync failed: {e}"));
                ctx.db.finish_job(job, JobState::Failed, &serde_json::json!({}), Some(&e.to_string())).await?;
                eprintln!("{name}: sync failed: {e}");
                reports.push(serde_json::json!({"repository": name, "error": e.to_string()}));
                failed += 1;
            }
        }
        logs.close(job);
    }
    if out.json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    }
    Ok(if failed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

async fn snapshot(ctx: &Context, cmd: SnapshotCommand, out: &Output) -> Result<()> {
    match cmd {
        SnapshotCommand::List { repo } => {
            let row = ctx.db.repository(&repo).await?;
            let snaps = ctx.db.snapshots(row.id).await?;
            let pubs = ctx.db.publications(Some(row.id)).await?;
            out.print(&snaps, || {
                table(
                    &["ID", "CREATED", "FILES", "SIZE", "PUBLISHED AT"],
                    snaps
                        .iter()
                        .map(|s| {
                            let at: Vec<&str> =
                                pubs.iter().filter(|p| p.snapshot_id == Some(s.id)).map(|p| p.path.as_str()).collect();
                            vec![
                                format!("#{}", s.id),
                                to_rfc3339(s.created_at),
                                s.file_count.to_string(),
                                human_bytes(s.total_size as u64),
                                at.join(", "),
                            ]
                        })
                        .collect(),
                )
            });
        }
        SnapshotCommand::Show { id, files } => {
            let s = ctx.db.snapshot(id).await?;
            let entries = if files { ctx.db.snapshot_entries(id).await? } else { Vec::new() };
            out.print(&serde_json::json!({"snapshot": s, "files": entries}), || {
                println!("snapshot #{} created {}", s.id, to_rfc3339(s.created_at));
                println!("files {} size {}", s.file_count, human_bytes(s.total_size as u64));
                println!("{}", serde_json::to_string_pretty(&s.summary).unwrap_or_default());
                for e in &entries {
                    println!("{} {:>10} {} {}", e.kind.chars().next().unwrap_or('?'), e.size, &e.sha256[..12], e.path);
                }
            });
        }
        SnapshotCommand::Delete { id } => {
            ctx.db.delete_snapshot(id).await?;
            println!("deleted snapshot #{id} (run `rustyrepo gc` to free space)");
        }
    }
    Ok(())
}

async fn publications(ctx: &Context, out: &Output) -> Result<()> {
    let pubs = ctx.db.publications(None).await?;
    let repos: std::collections::HashMap<i64, String> =
        ctx.db.repositories().await?.into_iter().map(|r| (r.id, r.name)).collect();
    out.print(&pubs, || {
        table(
            &["PATH", "REPOSITORY", "FOLLOWS", "SNAPSHOT", "PUBLISHED"],
            pubs.iter()
                .map(|p| {
                    vec![
                        p.path.clone(),
                        repos.get(&p.repository_id).cloned().unwrap_or_default(),
                        if p.follow_latest { "latest".into() } else { "-".into() },
                        p.snapshot_id.map(|s| format!("#{s}")).unwrap_or("-".into()),
                        p.published_at.map(to_rfc3339).unwrap_or("-".into()),
                    ]
                })
                .collect(),
        )
    });
    Ok(())
}

async fn job(ctx: &Context, cmd: JobCommand, out: &Output, logs: &JobLogs) -> Result<()> {
    match cmd {
        JobCommand::List { repo, limit } => {
            let repository_id = match repo {
                Some(r) => Some(ctx.db.repository(&r).await?.id),
                None => None,
            };
            let jobs = ctx.db.jobs(&JobFilter { repository_id, limit: Some(limit), ..Default::default() }).await?;
            let names: std::collections::HashMap<i64, String> =
                ctx.db.repositories().await?.into_iter().map(|r| (r.id, r.name)).collect();
            out.print(&jobs, || {
                table(
                    &["ID", "KIND", "REPOSITORY", "STATE", "STARTED", "DURATION", "ERROR"],
                    jobs.iter()
                        .map(|j| {
                            vec![
                                j.id.to_string(),
                                j.kind.clone(),
                                j.repository_id.and_then(|r| names.get(&r).cloned()).unwrap_or("-".into()),
                                j.state.as_str().into(),
                                j.started_at.map(to_rfc3339).unwrap_or("-".into()),
                                match (j.started_at, j.finished_at) {
                                    (Some(s), Some(f)) => format!("{}s", f - s),
                                    _ => "-".into(),
                                },
                                j.error.clone().unwrap_or_default(),
                            ]
                        })
                        .collect(),
                )
            });
        }
        JobCommand::Show { id } => {
            let j = ctx.db.job(id).await?;
            out.print(&j, || println!("{}", serde_json::to_string_pretty(&j).unwrap_or_default()));
        }
        JobCommand::Cancel { id } => {
            if ctx.db.cancel_queued_job(id, "cancelled by cli").await? {
                println!("cancelled job #{id}");
            } else {
                bail!("job #{id} is not queued; to cancel a running job use --server with the daemon");
            }
        }
        JobCommand::Log { id, follow: _ } => {
            ctx.db.job(id).await?;
            let p = logs.path(id);
            match std::fs::read_to_string(&p) {
                Ok(t) => print!("{t}"),
                Err(_) => println!("(no log for job {id})"),
            }
        }
    }
    Ok(())
}

pub async fn createrepo(a: CreaterepoArgs, out: &Output) -> Result<ExitCode> {
    use rr_rpm::compress::Compression;
    let compression = match a.compress_type.as_str() {
        "gz" | "gzip" => Compression::Gz,
        "xz" => Compression::Xz,
        "zstd" | "zst" => Compression::Zstd,
        "bz2" | "bzip2" => Compression::Bz2,
        other => bail!("unknown compression {other:?} (gz, xz, zstd, bz2)"),
    };
    let mut opts = rr_rpm::createrepo::Options {
        compression,
        update: a.update,
        keep_extra: a.keep_all_metadata,
        groupfile: a.groupfile,
        revision: a.revision,
        ..Default::default()
    };
    if let Some(w) = a.workers {
        opts.workers = w;
    }
    let dir = a.dir.clone();
    let started = std::time::Instant::now();
    let s = tokio::task::spawn_blocking(move || rr_rpm::createrepo::createrepo(&dir, &opts)).await??;
    out.print(&s, || {
        println!(
            "{}: {} packages ({} read, {} reused) in {:.1}s",
            a.dir.display(),
            s.packages,
            s.parsed,
            s.reused,
            started.elapsed().as_secs_f64()
        );
        for e in &s.errors {
            println!("  skipped: {e}");
        }
    });
    Ok(if s.errors.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

async fn token(ctx: &Context, cmd: TokenCommand, out: &Output) -> Result<()> {
    match cmd {
        TokenCommand::Create { name } => {
            rr_core::model::validate_name(&name).map_err(|e| anyhow!(e))?;
            let (token, hash) = rr_web::auth::new_token();
            ctx.db.create_api_token(&name, &hash, "cli").await?;
            ctx.db.audit("cli", "token.create", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            out.print(&serde_json::json!({"name": name, "token": token}), || {
                println!("{token}");
                eprintln!("Store this token now; it cannot be shown again.");
            });
        }
        TokenCommand::List => {
            let t = ctx.db.api_tokens().await?;
            out.print(&t, || {
                table(
                    &["NAME", "CREATED", "BY", "LAST USED"],
                    t.iter()
                        .map(|t| {
                            vec![
                                t.name.clone(),
                                to_rfc3339(t.created_at),
                                t.created_by.clone(),
                                t.last_used.map(to_rfc3339).unwrap_or("-".into()),
                            ]
                        })
                        .collect(),
                )
            });
        }
        TokenCommand::Delete { name } => {
            ctx.db.delete_api_token(&name).await?;
            ctx.db.audit("cli", "token.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted token {name}");
        }
    }
    Ok(())
}

/// Reads a password from stdin; on a terminal without echo.
fn read_password() -> Result<String> {
    use std::io::{BufRead, IsTerminal};
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprint!("Password: ");
        let _ = std::process::Command::new("stty").arg("-echo").status();
    }
    let mut line = String::new();
    let res = std::io::stdin().lock().read_line(&mut line);
    if tty {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    res?;
    let pw = line.trim_end_matches(['\r', '\n']).to_string();
    if pw.len() < 8 {
        bail!("the password must have at least 8 characters");
    }
    Ok(pw)
}

async fn content_user(ctx: &Context, cmd: ContentUserCommand, out: &Output) -> Result<()> {
    match cmd {
        ContentUserCommand::Set { name } => {
            rr_core::model::validate_name(&name).map_err(|e| anyhow!(e))?;
            let pw = read_password()?;
            let hash = tokio::task::spawn_blocking(move || rr_web::auth::hash_password(&pw)).await?;
            ctx.db.set_content_user(&name, &hash).await?;
            ctx.db.audit("cli", "content_user.set", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("content user {name} saved (the daemon picks it up within 30 s)");
        }
        ContentUserCommand::List => {
            let users: Vec<String> = ctx.db.content_users().await?.into_iter().map(|(n, _)| n).collect();
            out.print(&users, || {
                for u in &users {
                    println!("{u}");
                }
            });
        }
        ContentUserCommand::Delete { name } => {
            ctx.db.delete_content_user(&name).await?;
            ctx.db.audit("cli", "content_user.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted content user {name}");
        }
    }
    Ok(())
}
