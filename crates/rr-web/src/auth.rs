//! Authentication and authorisation of the admin listener.
//!
//! Every API route has an [`Access`] level in [`crate::api::ROUTES`]. The
//! [`authorize`] middleware identifies the caller — a bearer token (service
//! account or personal) or a session cookie (root, LDAP or OIDC login) —
//! checks the role, CSRF token (cookie sessions, state-changing requests),
//! the repository scope of service tokens, and where root may come from.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Mutex;
use std::time::Instant;

use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rr_auth::ldap::{Ldap, LdapError};
use rr_auth::oidc::Oidc;
use rr_auth::{LoginLimiter, Role};
use rr_core::auth_config::AuthConfig;
use rr_core::model::Cidr;
use rr_core::{Checksum, ChecksumAlgo};
use serde::Serialize;
use serde_json::json;

use crate::AppState;

pub const SESSION_COOKIE: &str = "rr_session";
pub const OIDC_COOKIE: &str = "rr_oidc";
pub const CSRF_HEADER: &str = "x-csrf-token";

/// Who made an API request, as written to the audit log (request
/// extension).
#[derive(Debug, Clone)]
pub struct Actor(pub String);

/// The client's address (after trusted proxies).
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrincipalKind {
    Root,
    Ldap,
    Oidc,
    Service,
}

#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id_hash: String,
    pub csrf: String,
    pub expires_at: i64,
}

/// An authenticated caller (request extension).
#[derive(Debug, Clone)]
pub struct Principal {
    /// `root`, `ldap:alice`, `oidc:alice`, `token:ci`.
    pub name: String,
    pub kind: PrincipalKind,
    pub role: Role,
    /// Service tokens limited to some repositories.
    pub repositories: Option<Vec<String>>,
    pub session: Option<SessionInfo>,
}

/// Who may call a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Anyone, also without credentials.
    Public,
    /// Any authenticated principal.
    Authenticated,
    /// LDAP and OIDC users (their own tokens); not root, not service tokens.
    Personal,
    /// At least this role.
    Role(Role),
}

pub(crate) struct PendingLogin {
    pub nonce: String,
    pub verifier: String,
    pub return_to: String,
    pub created: Instant,
}

pub(crate) struct PendingDevice {
    pub device_code: String,
    pub verifier: String,
    pub token_name: String,
    pub created: Instant,
    pub expires_in: u64,
}

/// Authentication state shared by the admin listener.
pub struct AuthState {
    pub cfg: AuthConfig,
    pub ldap: Option<Ldap>,
    pub oidc: Option<std::sync::Arc<Oidc>>,
    pub limiter: LoginLimiter,
    pub(crate) pending: Mutex<HashMap<String, PendingLogin>>,
    pub(crate) devices: Mutex<HashMap<String, PendingDevice>>,
    root_allow: Vec<Cidr>,
    trusted_proxies: Vec<Cidr>,
}

impl AuthState {
    /// Takes over failed-login counters and logins in progress from the
    /// state of the previous configuration.
    pub(crate) fn adopt(&self, old: &AuthState) {
        self.limiter.adopt(&old.limiter);
        fn take<T: Default>(m: &Mutex<T>) -> T {
            std::mem::take(&mut *m.lock().unwrap_or_else(|e| e.into_inner()))
        }
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = take(&old.pending);
        *self.devices.lock().unwrap_or_else(|e| e.into_inner()) = take(&old.devices);
    }

    pub fn new(cfg: &AuthConfig, user_agent: &str) -> Result<Self, String> {
        let ldap = cfg.ldap.as_ref().map(Ldap::new).transpose().map_err(|e| e.to_string())?;
        let oidc = match &cfg.oidc {
            Some(o) => Some(std::sync::Arc::new(
                Oidc::new(o, cfg.public_url.as_deref().unwrap_or_default(), user_agent).map_err(|e| e.to_string())?,
            )),
            None => None,
        };
        Ok(Self {
            ldap,
            oidc,
            limiter: LoginLimiter::new(cfg.max_failures, cfg.lockout()),
            pending: Mutex::new(HashMap::new()),
            devices: Mutex::new(HashMap::new()),
            root_allow: cfg.root_allow(),
            trusted_proxies: cfg.trusted_proxies(),
            cfg: cfg.clone(),
        })
    }

    pub fn root_allowed(&self, ip: IpAddr) -> bool {
        self.root_allow.iter().any(|c| c.contains(ip))
    }

    /// The client address: the peer, or for trusted proxies the last
    /// untrusted address in `X-Forwarded-For`.
    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let trusted = |ip: IpAddr| self.trusted_proxies.iter().any(|c| c.contains(ip));
        if !trusted(peer) {
            return peer;
        }
        let hops: Vec<IpAddr> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .filter_map(|s| s.trim().parse().ok())
            .collect();
        hops.into_iter().rev().find(|ip| !trusted(*ip)).unwrap_or(peer)
    }

    /// Drops expired OIDC login and device states.
    pub fn purge_pending(&self) {
        self.pending.lock().unwrap().retain(|_, p| p.created.elapsed().as_secs() < 600);
        self.devices.lock().unwrap().retain(|_, d| d.created.elapsed().as_secs() < d.expires_in);
    }
}

/// A new random token (shown once) and its stored hash.
pub fn new_token() -> (String, String) {
    let token = format!("rr_{}", rr_auth::random_hex(32));
    let hash = token_hash(&token);
    (token, hash)
}

pub fn token_hash(token: &str) -> String {
    Checksum::of(ChecksumAlgo::Sha256, token.as_bytes()).value
}

pub use rr_auth::{hash_password, verify_password};

/// Standard base64 (with or without padding).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD_NO_PAD.decode(s.trim_end_matches('=')).ok()
}

pub(crate) fn error(status: StatusCode, msg: &str) -> Response {
    let body = axum::Json(json!({"error": msg}));
    if status == StatusCode::UNAUTHORIZED {
        (status, [(header::WWW_AUTHENTICATE, "Bearer realm=\"rustyrepo\"")], body).into_response()
    } else {
        (status, body).into_response()
    }
}

/// Value of a cookie in the request.
pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

fn kind_of(principal: &str) -> PrincipalKind {
    if principal == "root" {
        PrincipalKind::Root
    } else if principal.starts_with("oidc:") {
        PrincipalKind::Oidc
    } else {
        PrincipalKind::Ldap
    }
}

/// Identifies the caller. `Ok(None)`: no credentials. `Err`: credentials
/// that do not work (the response to send).
async fn authenticate(s: &AppState, headers: &HeaderMap, ip: IpAddr) -> Result<Option<Principal>, Response> {
    let db = &s.runner.context().db;
    let internal = |e: rr_db::DbError| error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    if let Some(token) = bearer(headers) {
        let Some(t) = db.use_api_token(&token_hash(token)).await.map_err(internal)? else {
            return Err(error(StatusCode::UNAUTHORIZED, "invalid or expired token"));
        };
        let token_role: Role = t.role.parse().unwrap_or(Role::Viewer);
        if t.kind == "service" {
            return Ok(Some(Principal {
                name: format!("token:{}", t.name),
                kind: PrincipalKind::Service,
                role: token_role,
                repositories: t.repositories,
                session: None,
            }));
        }
        // Personal token: the owner must still be allowed.
        let role = if let Some(user) = t.owner.strip_prefix("ldap:") {
            let Some(ldap) = &s.auth().ldap else {
                return Err(error(StatusCode::UNAUTHORIZED, "LDAP login is not configured"));
            };
            match ldap.lookup(user).await {
                Ok(Some(u)) => match u.role {
                    Some(r) => r.min(token_role),
                    None => return Err(error(StatusCode::UNAUTHORIZED, "user no longer has a role")),
                },
                Ok(None) => return Err(error(StatusCode::UNAUTHORIZED, "user no longer exists or is disabled")),
                Err(LdapError::Unavailable(e)) => {
                    return Err(error(StatusCode::SERVICE_UNAVAILABLE, &format!("cannot check the user: {e}")));
                }
                Err(e) => return Err(error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())),
            }
        } else if t.owner.starts_with("oidc:") && s.auth().oidc.is_some() {
            token_role
        } else {
            return Err(error(StatusCode::UNAUTHORIZED, "the token's login method is not configured"));
        };
        return Ok(Some(Principal { kind: kind_of(&t.owner), name: t.owner, role, repositories: None, session: None }));
    }
    if let Some(sid) = cookie(headers, SESSION_COOKIE) {
        let idle = s.auth().cfg.session_idle().as_secs() as i64;
        let Some(row) = db.touch_session(&token_hash(sid), idle).await.map_err(internal)? else {
            return Err(error(StatusCode::UNAUTHORIZED, "session expired"));
        };
        let kind = kind_of(&row.principal);
        if kind == PrincipalKind::Root && !s.auth().root_allowed(ip) {
            return Err(error(StatusCode::FORBIDDEN, "root is not allowed from this address"));
        }
        return Ok(Some(Principal {
            name: row.principal,
            kind,
            role: row.role.parse().unwrap_or(Role::Viewer),
            repositories: None,
            session: Some(SessionInfo { id_hash: row.id_hash, csrf: row.csrf, expires_at: row.expires_at }),
        }));
    }
    Ok(None)
}

/// The access level of a route (`axum` path syntax).
pub fn route_access(method: &Method, path: &str) -> Option<Access> {
    let path = path.replace("{*", "{");
    crate::api::ROUTES
        .iter()
        .find(|(m, p, _)| m.eq_ignore_ascii_case(method.as_str()) && *p == path)
        .map(|(_, _, a)| *a)
}

/// Whether a repository-scoped service token may call this route.
async fn in_scope(s: &AppState, scope: &[String], route: &str, uri_path: &str) -> bool {
    let segs: Vec<&str> = uri_path.trim_start_matches('/').split('/').collect();
    let decode = |seg: &str| percent_encoding::percent_decode_str(seg).decode_utf8_lossy().into_owned();
    if route.starts_with("/api/v1/repositories/{name}") {
        return segs.get(3).is_some_and(|n| scope.contains(&decode(n)));
    }
    if route.starts_with("/api/v1/snapshots/{id}") {
        let Some(id) = segs.get(3).and_then(|i| i.parse::<i64>().ok()) else { return false };
        let db = &s.runner.context().db;
        let Ok(snap) = db.snapshot(id).await else { return false };
        return db.repository_by_id(snap.repository_id).await.is_ok_and(|r| scope.contains(&r.name));
    }
    if route.starts_with("/api/v1/jobs/{id}") {
        let Some(id) = segs.get(3).and_then(|i| i.parse::<i64>().ok()) else { return false };
        let db = &s.runner.context().db;
        let Ok(job) = db.job(id).await else { return false };
        let Some(repo_id) = job.repository_id else { return false };
        return db.repository_by_id(repo_id).await.is_ok_and(|r| scope.contains(&r.name));
    }
    matches!(route, "/api/v1/status" | "/api/v1/openapi.json" | "/api/v1/auth/me")
}

/// Authentication and authorisation for every API route.
pub async fn authorize(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    matched: Option<MatchedPath>,
    mut req: Request,
    next: Next,
) -> Response {
    let ip = s.auth().client_ip(peer.ip(), req.headers());
    let route = matched.as_ref().map(MatchedPath::as_str).unwrap_or_default().to_string();
    // Routes missing from the table are refused (a test keeps the table complete).
    let access = route_access(req.method(), &route).unwrap_or(Access::Role(Role::Admin));
    let principal = match authenticate(&s, req.headers(), ip).await {
        Ok(p) => p,
        Err(_) if access == Access::Public => None,
        Err(resp) => return resp,
    };
    if let Some(p) = &principal {
        let ok = match access {
            Access::Public | Access::Authenticated => true,
            Access::Personal => matches!(p.kind, PrincipalKind::Ldap | PrincipalKind::Oidc),
            Access::Role(r) => p.role >= r,
        };
        if !ok {
            return error(StatusCode::FORBIDDEN, "not allowed for your role");
        }
        // Cookie sessions: state-changing requests need the CSRF token.
        if let Some(sess) = &p.session
            && !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
            && access != Access::Public
        {
            let sent = req.headers().get(CSRF_HEADER).and_then(|v| v.to_str().ok()).unwrap_or_default();
            if !rr_auth::constant_time_eq(sent.as_bytes(), sess.csrf.as_bytes()) {
                return error(StatusCode::FORBIDDEN, "missing or wrong CSRF token");
            }
        }
        if let Some(scope) = &p.repositories
            && access != Access::Public
            && !in_scope(&s, scope, &route, req.uri().path()).await
        {
            return error(StatusCode::FORBIDDEN, "the token is limited to other repositories");
        }
        req.extensions_mut().insert(Actor(p.name.clone()));
    } else if access != Access::Public {
        return error(StatusCode::UNAUTHORIZED, "authentication required");
    } else {
        req.extensions_mut().insert(Actor(format!("anonymous@{ip}")));
    }
    req.extensions_mut().insert(ClientIp(ip));
    req.extensions_mut().insert(principal);
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_base64() {
        let (t, h) = new_token();
        assert!(t.starts_with("rr_") && t.len() == 67);
        assert_eq!(token_hash(&t), h);
        assert_eq!(base64_decode("YWxpY2U6czNjcmV0").unwrap(), b"alice:s3cret");
        assert_eq!(base64_decode("YQ==").unwrap(), b"a");
        assert!(base64_decode("!!!!").is_none());
    }

    #[test]
    fn cookies_and_bearer() {
        let mut h = HeaderMap::new();
        h.append(header::COOKIE, "a=1; rr_session=abc".parse().unwrap());
        h.append(header::COOKIE, "b=2".parse().unwrap());
        assert_eq!(cookie(&h, "rr_session"), Some("abc"));
        assert_eq!(cookie(&h, "b"), Some("2"));
        assert_eq!(cookie(&h, "c"), None);
        h.insert(header::AUTHORIZATION, "bearer rr_x".parse().unwrap());
        assert_eq!(bearer(&h), Some("rr_x"));
        h.insert(header::AUTHORIZATION, "Basic eA==".parse().unwrap());
        assert_eq!(bearer(&h), None);
    }

    #[test]
    fn client_ip_behind_proxies() {
        let cfg: AuthConfig = toml::from_str("trusted_proxies = [\"10.0.0.0/8\"]").unwrap();
        let a = AuthState::new(&cfg, "t").unwrap();
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "203.0.113.9, 198.51.100.7, 10.1.1.1".parse().unwrap());
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // Untrusted peer: header ignored.
        assert_eq!(a.client_ip(ip("192.0.2.1"), &h), ip("192.0.2.1"));
        // Trusted proxy chain: the last untrusted hop.
        assert_eq!(a.client_ip(ip("10.0.0.1"), &h), ip("198.51.100.7"));
        assert_eq!(a.client_ip(ip("10.0.0.1"), &HeaderMap::new()), ip("10.0.0.1"));
        assert!(a.root_allowed(ip("127.0.0.1")) && a.root_allowed(ip("::1")) && !a.root_allowed(ip("10.0.0.1")));
    }
}
