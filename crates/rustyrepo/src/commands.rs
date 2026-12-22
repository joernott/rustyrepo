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

pub async fn dispatch(
    ctx: &Context,
    cmd: Command,
    declared: &ApplyFile,
    out: &Output,
    logs: &JobLogs,
) -> Result<ExitCode> {
    match cmd {
        Command::Apply(a) => apply(ctx, a, declared, out).await?,
        Command::Export { toml } => {
            let f = rr_sync::apply::export(ctx).await?;
            if toml {
                print!("{}", toml::to_string_pretty(&f)?);
            } else {
                print!("{}", rr_core::config_load::to_yaml(None, &f).map_err(|e| anyhow!(e))?);
            }
        }
        Command::Remote { command } => remote(ctx, command, out).await?,
        Command::Monitor { command } => monitor(ctx, command, out).await?,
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
                println!(
                    "checked {} blobs ({}), {} corrupt, {} missing",
                    r.checked,
                    human_bytes(r.bytes),
                    r.corrupt.len(),
                    r.missing.len()
                );
                for c in &r.corrupt {
                    println!("  corrupt: {c}");
                }
                for m in &r.missing {
                    println!("  missing: {m}");
                }
            });
            if !r.corrupt.is_empty() || !r.missing.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Usage => {
            let r = serde_json::to_value(rr_sync::maint::usage(ctx).await?)?;
            out.print(&r, || print_usage(&r));
        }
        Command::Closure(a) => {
            let r = rr_sync::closure::closure(ctx, &a.repo, a.snapshot, &a.lookaside, a.newest).await?;
            let v = serde_json::to_value(&r)?;
            out.print(&v, || print_closure(&v));
            if !r.unresolved.is_empty() {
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
        Command::Root { command: RootCommand::ResetPassword } => {
            let pw = read_secret("new root password", ROOT_MIN_PASSWORD)?;
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) && read_secret("repeat", 0)? != pw {
                bail!("the passwords differ");
            }
            set_root_password(&ctx.db, pw).await?;
            let n = ctx.db.delete_sessions_of("root").await?;
            println!("root password set; {n} root sessions ended");
        }
        Command::Session { command } => session(ctx, command, out).await?,
        Command::ContentUser { command } => content_user(ctx, command, out).await?,
        Command::Init
        | Command::Config { .. }
        | Command::Version
        | Command::Createrepo(_)
        | Command::Serve
        | Command::Reload
        | Command::Health
        | Command::Login(_)
        | Command::Logout
        | Command::Auth { .. } => {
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
        KeyCommand::Import { name, file, passphrase_file } => {
            use std::io::{IsTerminal, Read};
            let data = if file.as_os_str() == "-" {
                let mut buf = Vec::new();
                std::io::stdin().read_to_end(&mut buf)?;
                buf
            } else {
                std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?
            };
            let mut pass = match &passphrase_file {
                Some(p) => Some(
                    std::fs::read_to_string(p)
                        .with_context(|| format!("reading {}", p.display()))?
                        .trim_end_matches(['\n', '\r'])
                        .to_string(),
                ),
                None => None,
            };
            let k = loop {
                match rr_sync::keys::import(ctx, &name, &data, pass.as_deref()).await {
                    // Ask once on a terminal (not when the key itself comes
                    // from standard input).
                    Err(e)
                        if pass.is_none()
                            && e.to_string().contains("protected by a passphrase")
                            && file.as_os_str() != "-"
                            && std::io::stdin().is_terminal() =>
                    {
                        pass = Some(read_secret("passphrase of the key", 0)?);
                    }
                    r => break r?,
                }
            };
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

async fn apply(ctx: &Context, a: ApplyArgs, declared: &ApplyFile, out: &Output) -> Result<()> {
    let file = match &a.file {
        Some(f) => rr_core::config_load::load(f)?.declared,
        None => declared.clone(),
    };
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
        RemoteCommand::Test { name } => {
            let r = rr_sync::probe::probe_remote(ctx, &name).await?;
            out.print(&r, || print_probe(&r));
        }
        RemoteCommand::Delete { name } => {
            ctx.db.delete_remote(&name).await?;
            ctx.db.audit("cli", "remote.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted remote {name}");
        }
    }
    Ok(())
}

async fn monitor(ctx: &Context, cmd: MonitorCommand, out: &Output) -> Result<()> {
    let ts = |t: Option<i64>| t.map_or("-".to_string(), rr_core::time::to_rfc3339);
    match cmd {
        MonitorCommand::List => {
            let mut rows = Vec::new();
            for m in ctx.db.monitors().await? {
                let spec = rr_jobs::monitor::spec_of(&m).map_err(|e| anyhow!(e))?;
                let st = rr_jobs::monitor::status(ctx, &m).await;
                rows.push(serde_json::json!({
                    "name": m.name, "repository": spec.repository, "package": spec.package,
                    "source": spec.source.kind.as_str(), "current_version": st.current,
                    "latest_version": m.latest_version, "pending": st.pending,
                    "checked_at": m.checked_at, "error": m.error,
                }));
            }
            out.print(&rows, || {
                table(
                    &["NAME", "REPOSITORY", "PACKAGE", "SOURCE", "CURRENT", "UPSTREAM", "CHECKED", "STATE"],
                    rows.iter()
                        .map(|r| {
                            let s = |k: &str| r[k].as_str().unwrap_or("-").to_string();
                            let state = if !r["error"].is_null() {
                                "error"
                            } else if r["pending"] == true {
                                "new version"
                            } else {
                                "ok"
                            };
                            vec![
                                s("name"),
                                s("repository"),
                                s("package"),
                                s("source"),
                                s("current_version"),
                                s("latest_version"),
                                ts(r["checked_at"].as_i64()),
                                state.into(),
                            ]
                        })
                        .collect(),
                )
            });
        }
        MonitorCommand::Show { name } => {
            let m = ctx.db.monitor(&name).await?;
            let spec = rr_jobs::monitor::spec_of(&m).map_err(|e| anyhow!(e))?.redacted();
            out.print(&spec, || {
                print!("{}", toml::to_string_pretty(&spec).unwrap_or_default());
                println!(
                    "\nupstream: {} (checked {}), handled: {}",
                    m.latest_version.as_deref().unwrap_or("-"),
                    ts(m.checked_at),
                    m.handled_version.as_deref().unwrap_or("-")
                );
                if let Some(e) = &m.error {
                    println!("error: {e}");
                }
            });
        }
        MonitorCommand::Delete { name } => {
            ctx.db.delete_monitor(&name).await?;
            ctx.db.audit("cli", "monitor.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted monitor {name}");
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
        SnapshotCommand::Diff { id, base } => {
            let d = rr_sync::diff::diff_snapshots(ctx, id, base).await?;
            out.print(&d, || print_diff(&d));
        }
    }
    Ok(())
}

/// Prints a closure report (from `rr_sync::closure` or the API).
pub fn print_closure(r: &serde_json::Value) {
    let un = r["unresolved"].as_array().cloned().unwrap_or_default();
    let look: Vec<String> = r["lookaside"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| format!("{} (#{})", l["repository"].as_str().unwrap_or_default(), l["snapshot"]))
        .collect();
    println!(
        "{} snapshot #{}{}: checked {} packages, {} with unresolved dependencies",
        r["repository"].as_str().unwrap_or_default(),
        r["snapshot"],
        if look.is_empty() { String::new() } else { format!(" with {}", look.join(", ")) },
        r["checked"],
        un.len()
    );
    for u in &un {
        println!("{}", u["package"].as_str().unwrap_or_default());
        for m in u["missing"].as_array().into_iter().flatten() {
            println!("  requires {}", m.as_str().unwrap_or_default());
        }
    }
}

/// Prints a usage report (from `rr_sync::maint::usage` or the API).
pub fn print_usage(r: &serde_json::Value) {
    let n = |v: &serde_json::Value| v.as_u64().unwrap_or_default();
    let rows = r["repositories"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| {
            vec![
                x["name"].as_str().unwrap_or_default().to_string(),
                n(&x["snapshots"]).to_string(),
                n(&x["blobs"]).to_string(),
                human_bytes(n(&x["bytes"])),
                human_bytes(n(&x["exclusive_bytes"])),
            ]
        })
        .collect();
    table(&["REPOSITORY", "SNAPSHOTS", "FILES", "SIZE", "ONLY HERE"], rows);
    println!();
    let amount = |k: &str| format!("{} files, {}", n(&r[k]["blobs"]), human_bytes(n(&r[k]["bytes"])));
    println!("pool          {}", amount("pool"));
    println!("referenced    {}", amount("referenced"));
    println!("unreferenced  {} (freed by gc after the grace period)", amount("unreferenced"));
    if r["disk"].is_object() {
        println!(
            "file system   {} free of {}",
            human_bytes(n(&r["disk"]["free_bytes"])),
            human_bytes(n(&r["disk"]["total_bytes"]))
        );
    }
}

pub fn print_probe(r: &rr_sync::probe::ProbeReport) {
    println!("{}: connection works ({:.1}s)", r.remote, r.duration_secs);
    println!("upstream  {}", r.transport);
    for d in &r.details {
        println!("found     {d}");
    }
    match &r.signature {
        Some(k) => println!("signature verified, key {k}"),
        None => println!("signature not checked (no gpg_keys)"),
    }
}

pub fn print_diff(d: &rr_sync::diff::SnapshotDiff) {
    match d.base {
        Some(b) => println!("snapshot #{} compared with #{b}", d.target),
        None => println!("snapshot #{} (no earlier snapshot)", d.target),
    }
    for u in &d.updated {
        println!("~ {} {}: {} -> {}", u.name, u.arch, u.from.join(", "), u.to.join(", "));
    }
    for p in &d.added {
        println!("+ {} {} {}", p.name, p.version, p.arch);
    }
    for p in &d.removed {
        println!("- {} {} {}", p.name, p.version, p.arch);
    }
    for s in &d.skipped {
        println!("! {} ({})", s.path, s.reason);
    }
    println!(
        "{} added, {} updated, {} removed, {} skipped, {} metadata files changed",
        d.added.len(),
        d.updated.len(),
        d.removed.len(),
        d.skipped.len(),
        d.other_changed
    );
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
        TokenCommand::Create { name, role, repositories, expires } => {
            rr_core::model::validate_name(&name).map_err(|e| anyhow!(e))?;
            for r in &repositories {
                ctx.db.repository(r).await?;
            }
            let expires_at = match &expires {
                Some(e) => Some(
                    rr_core::time::now()
                        + rr_core::time::parse_duration(e).ok_or_else(|| anyhow!("invalid duration {e:?}"))?.as_secs()
                            as i64,
                ),
                None => None,
            };
            let (token, hash) = rr_web::auth::new_token();
            let repos = (!repositories.is_empty()).then_some(repositories.as_slice());
            ctx.db
                .create_api_token(&rr_db::NewApiToken {
                    name: &name,
                    token_hash: &hash,
                    kind: "service",
                    owner: "",
                    role: role.as_str(),
                    repositories: repos,
                    expires_at,
                    created_by: "cli",
                })
                .await?;
            let details = serde_json::json!({"kind": "service", "role": role, "repositories": repos});
            ctx.db.audit("cli", "token.create", Some(&name), Some("cli"), &details).await?;
            out.print(&serde_json::json!({"name": name, "token": token, "role": role}), || {
                println!("{token}");
                eprintln!("Store this token now; it cannot be shown again.");
            });
        }
        TokenCommand::List => {
            let t = ctx.db.api_tokens(None).await?;
            print_tokens(&serde_json::to_value(&t)?, out);
        }
        TokenCommand::Delete { name, id } => {
            match (name, id) {
                (_, Some(id)) => ctx.db.delete_api_token(id).await?,
                (Some(name), None) => ctx.db.delete_api_token_named("", &name).await?,
                (None, None) => bail!("give a token name or --id"),
            }
            ctx.db.audit("cli", "token.delete", None, Some("cli"), &serde_json::json!({})).await?;
            println!("token deleted");
        }
    }
    Ok(())
}

/// Prints tokens (rows as JSON, from the database or the API).
pub fn print_tokens(t: &serde_json::Value, out: &Output) {
    let ts = |v: &serde_json::Value| v.as_i64().map(to_rfc3339).unwrap_or("-".into());
    out.print(t, || {
        table(
            &["ID", "NAME", "KIND", "OWNER", "ROLE", "REPOSITORIES", "EXPIRES", "LAST USED"],
            t.as_array()
                .into_iter()
                .flatten()
                .map(|t| {
                    vec![
                        t["id"].to_string(),
                        t["name"].as_str().unwrap_or_default().into(),
                        t["kind"].as_str().unwrap_or_default().into(),
                        t["owner"].as_str().filter(|o| !o.is_empty()).unwrap_or("-").into(),
                        t["role"].as_str().unwrap_or_default().into(),
                        t["repositories"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|r| r.as_str()).collect::<Vec<_>>().join(","))
                            .unwrap_or("all".into()),
                        ts(&t["expires_at"]),
                        ts(&t["last_used"]),
                    ]
                })
                .collect(),
        )
    });
}

pub const ROOT_MIN_PASSWORD: usize = 12;

pub async fn set_root_password(db: &rr_db::Db, pw: String) -> Result<()> {
    if pw.chars().count() < ROOT_MIN_PASSWORD {
        bail!("the root password needs at least {ROOT_MIN_PASSWORD} characters");
    }
    let hash = tokio::task::spawn_blocking(move || rr_auth::hash_password(&pw)).await?;
    db.set_local_password("root", &hash).await?;
    db.audit("cli", "root.password.reset", Some("root"), Some("cli"), &serde_json::json!({})).await?;
    tracing::warn!("the root password was reset on the command line");
    Ok(())
}

async fn session(ctx: &Context, cmd: SessionCommand, out: &Output) -> Result<()> {
    match cmd {
        SessionCommand::List => {
            let s = ctx.db.sessions().await?;
            print_sessions(&serde_json::to_value(&s)?, out);
        }
        SessionCommand::End { principal } => {
            let s = ctx.db.delete_sessions_of(&principal).await?;
            let t = ctx.db.delete_api_tokens_of(&principal).await?;
            let details = serde_json::json!({"sessions": s, "tokens": t});
            ctx.db.audit("cli", "sessions.end", Some(&principal), Some("cli"), &details).await?;
            println!("{principal}: {s} sessions ended, {t} personal tokens revoked");
        }
    }
    Ok(())
}

pub fn print_sessions(s: &serde_json::Value, out: &Output) {
    let ts = |v: &serde_json::Value| v.as_i64().map(to_rfc3339).unwrap_or("-".into());
    out.print(s, || {
        table(
            &["PRINCIPAL", "ROLE", "FROM", "STARTED", "LAST SEEN", "EXPIRES"],
            s.as_array()
                .into_iter()
                .flatten()
                .map(|r| {
                    vec![
                        r["principal"].as_str().unwrap_or_default().into(),
                        r["role"].as_str().unwrap_or_default().into(),
                        r["ip"].as_str().unwrap_or("-").into(),
                        ts(&r["created_at"]),
                        ts(&r["last_seen"]),
                        ts(&r["expires_at"]),
                    ]
                })
                .collect(),
        )
    });
}

/// `rustyrepo auth test-ldap|test-oidc`
pub async fn auth_test(config: &rr_core::config::Config, cmd: AuthCommand) -> Result<ExitCode> {
    match cmd {
        AuthCommand::TestLdap { username, password } => {
            let cfg =
                config.auth.ldap.as_ref().ok_or_else(|| anyhow!("no [auth.ldap] section in the configuration"))?;
            let ldap = rr_auth::ldap::Ldap::new(cfg)?;
            let user = if password {
                let pw = read_secret(&format!("password of {username}"), 0)?;
                ldap.authenticate(&username, &pw).await?
            } else {
                ldap.lookup(&username).await?
            };
            match user {
                None if password => println!("{username}: unknown user, wrong password or disabled account"),
                None => println!("{username}: not found (or disabled)"),
                Some(u) => {
                    println!("user   {} ({})", u.username, u.dn);
                    for g in &u.groups {
                        println!("group  {g}");
                    }
                    match u.role {
                        Some(r) => println!("role   {r}"),
                        None => println!("role   none: no group is mapped in [auth.ldap.roles]; login is refused"),
                    }
                }
            }
        }
        AuthCommand::TestOidc => {
            let cfg =
                config.auth.oidc.as_ref().ok_or_else(|| anyhow!("no [auth.oidc] section in the configuration"))?;
            let base = config.auth.public_url.as_deref().unwrap_or_default();
            let oidc = rr_auth::oidc::Oidc::new(cfg, base, &config.sync.user_agent)?;
            oidc.ready().await?;
            let req = oidc.authorize().await?;
            println!("identity provider {} reachable", cfg.issuer);
            println!("redirect URI to register: {}", oidc.redirect_uri());
            println!("authorization URL: {}", req.url);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Reads a secret: on a terminal without echo, otherwise one line of stdin.
pub fn read_secret(prompt: &str, min_len: usize) -> Result<String> {
    use std::io::{BufRead, IsTerminal};
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprint!("{prompt}: ");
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
    if pw.chars().count() < min_len {
        bail!("at least {min_len} characters are needed");
    }
    Ok(pw)
}

async fn content_user(ctx: &Context, cmd: ContentUserCommand, out: &Output) -> Result<()> {
    match cmd {
        ContentUserCommand::Set { name } => {
            rr_core::model::validate_name(&name).map_err(|e| anyhow!(e))?;
            let pw = read_secret("Password", 8)?;
            let hash = tokio::task::spawn_blocking(move || rr_auth::hash_password(&pw)).await?;
            ctx.db.set_content_user(&name, &hash).await?;
            ctx.db.audit("cli", "content-user.set", Some(&name), Some("cli"), &serde_json::json!({})).await?;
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
            ctx.db.audit("cli", "content-user.delete", Some(&name), Some("cli"), &serde_json::json!({})).await?;
            println!("deleted content user {name}");
        }
    }
    Ok(())
}
