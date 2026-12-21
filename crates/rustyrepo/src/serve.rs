//! `rustyrepo serve`: the daemon (content listener, admin API, job runner,
//! scheduler).

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use rr_core::config::Config;
use rr_core::logging::JobLogs;
use rr_jobs::{JobRunner, Scheduler};
use rr_web::{AppState, Listener};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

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

pub async fn serve(config: Config, logs: JobLogs) -> Result<ExitCode> {
    if !config.database_path().exists() {
        anyhow::bail!("{} does not exist; run `rustyrepo init` first", config.database_path().display());
    }
    let ctx = Arc::new(rr_sync::Context::open(config).await?);
    // Bind first, so a port conflict fails the start before anything runs.
    let content = Listener::bind("content", &ctx.config.content).await?;
    let admin = Listener::bind("admin", &ctx.config.admin).await?;
    let runner = JobRunner::new(ctx.clone(), logs);
    runner.recover().await.context("recovering interrupted jobs")?;
    let state = AppState::new(runner.clone()).await?;
    // LDAP/OIDC problems do not stop the daemon: root and tokens still work.
    if let Some(l) = &state.auth.ldap
        && let Err(e) = l.ready().await
    {
        warn!("LDAP: {e}; LDAP logins fail until the directory is reachable");
    }
    if let Some(o) = &state.auth.oidc
        && let Err(e) = o.ready().await
    {
        warn!("OIDC: {e}; OIDC logins fail until the identity provider is reachable");
    }
    let stop = CancellationToken::new();

    let mut tasks = Vec::new();
    tasks.push(tokio::spawn(content.serve(rr_web::content_router(state.clone()), stop.clone())));
    tasks.push(tokio::spawn(admin.serve(rr_web::admin_router(state.clone()), stop.clone())));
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
    tokio::select! {
        _ = term.recv() => info!("SIGTERM received, shutting down"),
        _ = tokio::signal::ctrl_c() => info!("interrupt received, shutting down"),
    }
    sd_notify("STOPPING=1");
    stop.cancel();
    runner.shutdown(SHUTDOWN_GRACE).await;
    let _ = jobs.await;
    for t in tasks {
        let _ = tokio::time::timeout(Duration::from_secs(15), t).await;
    }
    info!("stopped");
    Ok(ExitCode::SUCCESS)
}
