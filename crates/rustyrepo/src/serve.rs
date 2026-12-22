//! `rustyrepo serve`: the daemon (content listener, admin API, job runner,
//! scheduler).

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rr_core::config::Config;
use rr_core::config_load::Loaded;
use rr_core::logging::{JobLogs, LogHandle};
use rr_jobs::{JobRunner, Scheduler};
use rr_web::{AppState, Listener};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

/// How long running jobs may continue after SIGTERM before they are cancelled.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(60);

/// Tells systemd (Type=notify) about our state, if it is listening.
fn sd_notify(msg: &str) {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else { return };
    let Ok(sock) = std::os::unix::net::UnixDatagram::unbound() else { return };
    let path = path.to_string_lossy().into_owned();
    let res = if let Some(abs) = path.strip_prefix('@') {
        #[cfg(target_os = "linux")]
        {
            use std::os::linux::net::SocketAddrExt;
            std::os::unix::net::SocketAddr::from_abstract_name(abs.as_bytes())
                .and_then(|a| sock.send_to_addr(msg.as_bytes(), &a))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = abs;
            return;
        }
    } else {
        sock.send_to(msg.as_bytes(), &path)
    };
    if let Err(e) = res {
        warn!("sd_notify: {e}");
    }
}

/// What a reload did; written to `<data_dir>/reload-status.json`, where
/// `rustyrepo reload` picks it up.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReloadReport {
    pub pid: u32,
    /// Unix time in milliseconds.
    pub finished_ms: i64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Changed settings that need a restart to take effect.
    #[serde(default)]
    pub restart_required: Vec<String>,
    /// Declared signing keys, remotes and repositories that were created,
    /// updated or deleted: (action, kind, name).
    #[serde(default)]
    pub changes: Vec<(String, String, String)>,
}

fn pid_file(data_dir: &Path) -> PathBuf {
    data_dir.join("daemon.pid")
}

fn status_file(data_dir: &Path) -> PathBuf {
    data_dir.join("reload-status.json")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// Applies the declarations of the configuration files.
async fn apply_declared(ctx: &rr_sync::Context, loaded: &Loaded) -> Result<Vec<(String, String, String)>, String> {
    for (collection, name, file) in &loaded.overridden {
        info!(
            collection,
            name,
            file = %file.display(),
            "the definition in this file is replaced by a change made through the UI or API ({})",
            rr_core::config_load::MANAGED_FILE
        );
    }
    if loaded.declared.is_empty() {
        return Ok(Vec::new());
    }
    let report = rr_sync::apply::apply(ctx, &loaded.declared, false).await.map_err(|e| e.to_string())?;
    let changes: Vec<_> = report
        .changes
        .iter()
        .filter(|c| c.action != rr_sync::apply::Action::Unchanged)
        .map(|c| (format!("{:?}", c.action).to_lowercase(), c.kind.to_string(), c.name.clone()))
        .collect();
    for (action, kind, name) in &changes {
        info!(action, kind, name, "configuration applied");
    }
    Ok(changes)
}

/// Re-reads the configuration of the running daemon.
struct Reloader {
    /// `--config` as given on the command line.
    given: Option<PathBuf>,
    ctx: Arc<rr_sync::Context>,
    state: AppState,
    log: LogHandle,
}

impl Reloader {
    async fn reload(&self) -> ReloadReport {
        let mut report = ReloadReport { pid: std::process::id(), ..Default::default() };
        match self.try_reload(&mut report).await {
            Ok(()) => {
                report.ok = true;
                info!(restart_required = ?report.restart_required, changes = report.changes.len(), "configuration reloaded");
            }
            Err(e) => {
                error!("configuration reload failed: {e}");
                report.error = Some(e);
            }
        }
        report.finished_ms = now_ms();
        let path = status_file(&self.ctx.paths.root);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(&report).unwrap_or_default();
        if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
            warn!("writing {}: {e}", path.display());
        }
        report
    }

    async fn try_reload(&self, report: &mut ReloadReport) -> Result<(), String> {
        // An invalid configuration changes nothing.
        let loaded = crate::cli::load_config(self.given.as_deref()).map_err(|e| format!("{e:#}"))?;
        let old = self.ctx.config();
        let mut new = loaded.config.clone();
        for ((name, was), (_, now)) in old.restart_only().into_iter().zip(new.restart_only()) {
            if was != now {
                warn!(setting = name, "changed in the configuration; takes effect after a restart");
                report.restart_required.push(name.to_string());
            }
        }
        // What the running process uses stays what it is.
        new.data_dir = old.data_dir.clone();
        new.database = old.database.clone();
        new.master_key = old.master_key.clone();
        new.content.listen = old.content.listen;
        new.content.tls = old.content.tls.clone();
        new.admin.listen = old.admin.listen;
        new.admin.tls = old.admin.tls.clone();

        self.log.apply(new.log.format, &new.log.level, &rr_core::logging::daemon_target(&new.log))?;
        self.ctx.set_config(new);
        self.state.set_managed_config(loaded.managed.clone());
        if let Err(e) = self.state.reload_config() {
            // E.g. an unreadable LDAP CA file: keep the old settings as a whole.
            self.ctx.set_config((*old).clone());
            let _ = self.log.apply(old.log.format, &old.log.level, &rr_core::logging::daemon_target(&old.log));
            return Err(e.to_string());
        }
        report.changes = apply_declared(&self.ctx, &loaded)
            .await
            .map_err(|e| format!("the settings were reloaded, but applying the declarations failed: {e}"))?;
        self.state.reload_access().await;
        Ok(())
    }
}

/// `rustyrepo reload`: checks the configuration, signals the daemon and
/// reports what it did.
pub async fn request_reload(loaded: Loaded) -> Result<ExitCode> {
    let data_dir = loaded.config.data_dir.clone();
    // Fail here, not in the daemon, if the declarations cannot be applied.
    if !loaded.declared.is_empty() && loaded.config.database_path().exists() {
        let ctx = rr_sync::Context::open(loaded.config.clone()).await?;
        rr_sync::apply::apply(&ctx, &loaded.declared, true).await.context("the declarations in the configuration")?;
    }
    let pid_path = pid_file(&data_dir);
    let pid: i32 = std::fs::read_to_string(&pid_path)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .filter(|p| Path::new(&format!("/proc/{p}")).exists())
        .with_context(|| format!("the daemon is not running (no live process in {})", pid_path.display()))?;
    let started = now_ms();
    let target = rustix::process::Pid::from_raw(pid).context("invalid pid")?;
    rustix::process::kill_process(target, rustix::process::Signal::HUP)
        .with_context(|| format!("signalling the daemon (pid {pid}); run this as root or as the daemon's user"))?;
    let status = status_file(&data_dir);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let report = std::fs::read_to_string(&status).ok().and_then(|t| serde_json::from_str::<ReloadReport>(&t).ok());
        if let Some(r) = report.filter(|r| r.pid == pid as u32 && r.finished_ms >= started) {
            for (action, kind, name) in &r.changes {
                println!("{action:<10} {kind:<11} {name}");
            }
            for s in &r.restart_required {
                eprintln!("warning: {s} changed; restart the daemon for it to take effect");
            }
            return match r.error {
                None => {
                    println!("configuration reloaded (pid {pid})");
                    Ok(ExitCode::SUCCESS)
                }
                Some(e) => bail!("the daemon could not reload: {e}"),
            };
        }
        if std::time::Instant::now() > deadline {
            bail!("the daemon (pid {pid}) did not report a result within 60 s; see its log");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn serve(loaded: Loaded, given: Option<PathBuf>, logs: JobLogs, log: LogHandle) -> Result<ExitCode> {
    let config: Config = loaded.config.clone();
    if !config.database_path().exists() {
        anyhow::bail!("{} does not exist; run `rustyrepo init` first", config.database_path().display());
    }
    let ctx = Arc::new(rr_sync::Context::open(config).await?);
    // Bind first, so a port conflict fails the start before anything runs.
    let content = Listener::bind("content", &ctx.config().content).await?;
    let admin = Listener::bind("admin", &ctx.config().admin).await?;
    let openapi = match &ctx.config().openapi {
        Some(cfg) => Some(Listener::bind("openapi", cfg).await?),
        None => None,
    };
    let runner = JobRunner::new(ctx.clone(), logs);
    runner.recover().await.context("recovering interrupted jobs")?;
    let state = AppState::new(runner.clone()).await?;
    state.set_managed_config(loaded.managed.clone());
    // LDAP/OIDC problems do not stop the daemon: root and tokens still work.
    if let Some(l) = &state.auth().ldap
        && let Err(e) = l.ready().await
    {
        warn!("LDAP: {e}; LDAP logins fail until the directory is reachable");
    }
    if let Some(o) = &state.auth().oidc
        && let Err(e) = o.ready().await
    {
        warn!("OIDC: {e}; OIDC logins fail until the identity provider is reachable");
    }
    // A broken declaration (say, a key file that is gone) must not keep the
    // existing repositories from being served.
    if let Err(e) = apply_declared(&ctx, &loaded).await {
        error!("applying the declarations in the configuration failed: {e}");
    }
    state.reload_access().await;
    let reloader = Reloader { given, ctx: ctx.clone(), state: state.clone(), log };
    let pid_path = pid_file(&ctx.paths.root);
    std::fs::write(&pid_path, format!("{}\n", std::process::id()))
        .with_context(|| format!("writing {}", pid_path.display()))?;
    let stop = CancellationToken::new();

    let mut tasks = Vec::new();
    tasks.push(tokio::spawn(content.serve(rr_web::content_router(state.clone()), stop.clone())));
    tasks.push(tokio::spawn(admin.serve(rr_web::admin_router(state.clone()), stop.clone())));
    if let Some(l) = openapi {
        tasks.push(tokio::spawn(l.serve(rr_web::openapi_router(state.clone()), stop.clone())));
    }
    let jobs = tokio::spawn({
        let r = runner.clone();
        async move { r.run().await }
    });
    tasks.push(tokio::spawn({
        let s = Scheduler::new(runner.clone());
        let stop = stop.clone();
        async move { s.run(stop).await }
    }));
    // Access rules can change through the CLI too; expired sessions and
    // tokens are removed.
    tasks.push(tokio::spawn({
        let state = state.clone();
        let stop = stop.clone();
        async move {
            let mut n = 0u32;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(30)) => {
                        state.reload_access().await;
                        n += 1;
                        if n.is_multiple_of(20) {
                            state.purge_auth().await;
                        }
                    }
                    _ = stop.cancelled() => return,
                }
            }
        }
    }));
    info!(version = env!("CARGO_PKG_VERSION"), "rustyrepo daemon started");
    sd_notify("READY=1\nSTATUS=serving");

    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut hup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    loop {
        tokio::select! {
            _ = term.recv() => { info!("SIGTERM received, shutting down"); break }
            _ = tokio::signal::ctrl_c() => { info!("interrupt received, shutting down"); break }
            _ = hup.recv() => {
                info!("SIGHUP received, reloading the configuration");
                sd_notify("RELOADING=1\nSTATUS=reloading");
                reloader.reload().await;
                sd_notify("READY=1\nSTATUS=serving");
            }
        }
    }
    sd_notify("STOPPING=1");
    let _ = std::fs::remove_file(&pid_path);
    stop.cancel();
    runner.shutdown(SHUTDOWN_GRACE).await;
    let _ = jobs.await;
    for t in tasks {
        let _ = tokio::time::timeout(Duration::from_secs(15), t).await;
    }
    info!("stopped");
    Ok(ExitCode::SUCCESS)
}
