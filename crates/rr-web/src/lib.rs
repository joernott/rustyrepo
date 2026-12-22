//! HTTP listeners of the Rustyrepo daemon.
//!
//! * content listener (`content.listen`): published repositories
//! * admin listener (`admin.listen`): web UI (`/ui/`), REST API,
//!   `/metrics`, `/healthz`, `/readyz`
//!
//! Both can use TLS (`tls = { cert, key }`, PEM files).

pub mod api;
pub mod apidocs;
pub mod auth;
pub mod auth_api;
pub mod content;
pub mod metrics;
pub mod ui;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use rr_core::config::ListenerConfig;
use rr_jobs::JobRunner;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

#[derive(Debug, thiserror::Error)]
pub enum WebError {
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    #[error("TLS: {0}")]
    Tls(String),
    #[error("authentication: {0}")]
    Auth(String),
}

/// Shared state of both listeners.
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

pub struct Inner {
    pub runner: JobRunner,
    pub metrics: metrics::Metrics,
    pub access: content::SharedAccess,
    pub started: Instant,
    listing: std::sync::atomic::AtomicBool,
    /// Canonical `public/` and `trees/` directories; served files must
    /// resolve below one of them (not the database, pool or staging).
    pub serve_roots: Vec<PathBuf>,
    auth: std::sync::RwLock<Arc<auth::AuthState>>,
    /// The file of the configuration directory that takes API changes.
    managed: std::sync::RwLock<Option<rr_core::config_load::ManagedFile>>,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AppState {
    pub async fn new(runner: JobRunner) -> Result<Self, WebError> {
        let ctx = runner.context().clone();
        let auth = auth::AuthState::new(&ctx.config().auth, &ctx.config().sync.user_agent).map_err(WebError::Auth)?;
        let access = content::AccessTable::load(&ctx).await.unwrap_or_default();
        let serve_roots = [&ctx.paths.public, &ctx.paths.trees]
            .into_iter()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
            .collect();
        Ok(Self(Arc::new(Inner {
            listing: ctx.config().content.directory_listing.into(),
            runner,
            metrics: metrics::Metrics::default(),
            access: Arc::new(tokio::sync::RwLock::new(access)),
            started: Instant::now(),
            serve_roots,
            auth: std::sync::RwLock::new(Arc::new(auth)),
            managed: Default::default(),
        })))
    }

    /// Where changes to remotes and repositories are written back to, so
    /// that the configuration files stay the description of the system.
    pub fn set_managed_config(&self, file: Option<rr_core::config_load::ManagedFile>) {
        *self.managed.write().unwrap_or_else(|e| e.into_inner()) = file;
    }

    pub fn managed_config(&self) -> Option<rr_core::config_load::ManagedFile> {
        self.managed.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The authentication state of the current configuration.
    pub fn auth(&self) -> Arc<auth::AuthState> {
        self.auth.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the content listener renders directory listings.
    pub fn listing(&self) -> bool {
        self.listing.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Takes over the reloadable settings of the context's current
    /// configuration: authentication (sessions, root, LDAP, OIDC) and
    /// directory listings. Failed-login counters and logins in progress
    /// carry over.
    pub fn reload_config(&self) -> Result<(), WebError> {
        let config = self.runner.context().config();
        let auth = auth::AuthState::new(&config.auth, &config.sync.user_agent).map_err(WebError::Auth)?;
        auth.adopt(&self.auth());
        *self.auth.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(auth);
        self.listing.store(config.content.directory_listing, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// Removes expired sessions, tokens and pending logins.
    pub async fn purge_auth(&self) {
        let db = &self.runner.context().db;
        let idle = self.auth().cfg.session_idle().as_secs() as i64;
        let _ = db.purge_sessions(idle).await;
        let _ = db.purge_expired_tokens(7 * 86_400).await;
        self.auth().purge_pending();
    }

    /// Re-reads publication access rules and content users.
    pub async fn reload_access(&self) {
        match content::AccessTable::load(self.runner.context()).await {
            Ok(t) => *self.access.write().await = t,
            Err(e) => error!("loading access rules: {e}"),
        }
    }
}

pub fn content_router(state: AppState) -> Router {
    Router::new().fallback(content::handler).with_state(state)
}

/// The OpenAPI listener (`openapi.listen`): the REST API with Swagger UI
/// at `/` and the OpenAPI document at `/openapi.json`, for developers.
pub fn openapi_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .merge(api::router(state.clone()))
        .merge(apidocs::router())
        .layer(axum::middleware::map_response(apidocs::security_headers))
        .with_state(state)
}

pub fn admin_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/metrics", get(metrics))
        .merge(api::router(state.clone()))
        .merge(ui::router())
        .layer(axum::middleware::map_response(ui::security_headers))
        .with_state(state)
}

async fn ready(State(s): State<AppState>) -> impl IntoResponse {
    match s.runner.context().db.repositories().await {
        Ok(_) => (StatusCode::OK, "ready".to_string()),
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, format!("database: {e}")),
    }
}

async fn metrics(State(s): State<AppState>) -> impl IntoResponse {
    ([(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4")], s.metrics.render(&s).await)
}

fn tls_acceptor(cfg: &rr_core::config::TlsConfig) -> Result<tokio_rustls::TlsAcceptor, WebError> {
    use rustls_pki_types::pem::PemObject;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&cfg.cert)
        .map_err(|e| WebError::Tls(format!("{}: {e}", cfg.cert.display())))?
        .collect::<Result<_, _>>()
        .map_err(|e| WebError::Tls(format!("{}: {e}", cfg.cert.display())))?;
    let key =
        PrivateKeyDer::from_pem_file(&cfg.key).map_err(|e| WebError::Tls(format!("{}: {e}", cfg.key.display())))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut sc = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| WebError::Tls(e.to_string()))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| WebError::Tls(e.to_string()))?;
    sc.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(tokio_rustls::TlsAcceptor::from(Arc::new(sc)))
}

/// A bound listener, ready to serve.
pub struct Listener {
    name: &'static str,
    tcp: tokio::net::TcpListener,
    tls: Option<tokio_rustls::TlsAcceptor>,
}

impl Listener {
    pub async fn bind(name: &'static str, cfg: &ListenerConfig) -> Result<Self, WebError> {
        let tls = cfg.tls.as_ref().map(tls_acceptor).transpose()?;
        let tcp = tokio::net::TcpListener::bind(cfg.listen)
            .await
            .map_err(|e| WebError::Io(format!("{name} listener {}", cfg.listen), e))?;
        Ok(Self { name, tcp, tls })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.tcp.local_addr().expect("bound socket")
    }

    /// Serves until `stop` is cancelled.
    pub async fn serve(self, app: Router, stop: CancellationToken) {
        let addr = self.local_addr();
        info!("{} listener on {}://{addr}", self.name, if self.tls.is_some() { "https" } else { "http" });
        match self.tls {
            None => {
                let res = axum::serve(self.tcp, app.into_make_service_with_connect_info::<SocketAddr>())
                    .with_graceful_shutdown(async move { stop.cancelled().await })
                    .await;
                if let Err(e) = res {
                    error!("{} listener: {e}", self.name);
                }
            }
            Some(acceptor) => serve_tls(self.name, self.tcp, acceptor, app, stop).await,
        }
    }
}

async fn serve_tls(
    name: &'static str,
    tcp: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    app: Router,
    stop: CancellationToken,
) {
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use hyper_util::server::conn::auto::Builder;
    use hyper_util::service::TowerToHyperService;
    loop {
        let (stream, peer) = tokio::select! {
            r = tcp.accept() => match r {
                Ok(c) => c,
                Err(e) => {
                    warn!("{name} listener: accept: {e}");
                    continue;
                }
            },
            _ = stop.cancelled() => return,
        };
        let acceptor = acceptor.clone();
        let app = app.clone().layer(axum::extract::connect_info::MockConnectInfo(peer));
        let stop = stop.clone();
        tokio::spawn(async move {
            let tls = match tokio::time::timeout(std::time::Duration::from_secs(30), acceptor.accept(stream)).await {
                Ok(Ok(s)) => s,
                _ => return,
            };
            let service = TowerToHyperService::new(app);
            let builder = Builder::new(TokioExecutor::new());
            let conn = builder.serve_connection_with_upgrades(TokioIo::new(tls), service);
            tokio::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                _ = stop.cancelled() => {
                    conn.as_mut().graceful_shutdown();
                    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), conn).await;
                }
            }
        });
    }
}
