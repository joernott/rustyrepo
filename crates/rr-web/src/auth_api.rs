//! Login, logout, OIDC flows, tokens, content users and sessions
//! (`/api/v1/auth/*`, `/api/v1/tokens`, `/api/v1/content-users`,
//! `/api/v1/sessions`).

use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use rr_auth::Role;
use rr_auth::ldap::LdapError;
use rr_auth::oidc::{DevicePoll, OidcError, OidcUser};
use rr_db::{DbError, NewApiToken, SessionRow};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::AppState;
use crate::api::{ApiError, ApiResult, audit_log, to_json};
use crate::auth::{
    Actor, ClientIp, OIDC_COOKIE, PendingDevice, PendingLogin, Principal, PrincipalKind, SESSION_COOKIE, new_token,
    token_hash,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/auth/providers", get(providers))
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/auth/me", get(me))
        .route("/api/v1/auth/oidc/login", get(oidc_login))
        .route("/api/v1/auth/oidc/callback", get(oidc_callback))
        .route("/api/v1/auth/oidc/device", post(device_start))
        .route("/api/v1/auth/oidc/device/poll", post(device_poll))
        .route("/api/v1/auth/tokens", get(my_tokens).post(create_my_token))
        .route("/api/v1/auth/tokens/{id}", delete(delete_my_token))
        .route("/api/v1/tokens", get(tokens).post(create_service_token))
        .route("/api/v1/tokens/{id}", delete(delete_token))
        .route("/api/v1/content-users", get(content_users))
        .route("/api/v1/content-users/{name}", put(set_content_user).delete(delete_content_user))
        .route("/api/v1/sessions", get(sessions).delete(end_sessions))
}

type P = Extension<Option<Principal>>;

fn principal(p: &P) -> Result<&Principal, ApiError> {
    p.0.as_ref().ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "authentication required".into()))
}

/// Audit entry for authentication events; source is the client address.
async fn auth_audit(s: &AppState, actor: &str, action: &str, ip: ClientIp, details: Value) {
    let _ = s.runner.context().db.audit(actor, action, None, Some(&ip.0.to_string()), &details).await;
}

fn invalid_login() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "invalid username or password".into())
}

fn duration(s: Option<&str>, default: Duration, max: Duration) -> Result<Duration, ApiError> {
    let d = match s {
        Some(s) => rr_core::time::parse_duration(s).ok_or_else(|| ApiError::bad(format!("invalid duration {s:?}")))?,
        None => default,
    };
    if d.is_zero() {
        return Err(ApiError::bad("duration must be positive"));
    }
    Ok(d.min(max))
}

fn cookie_header(s: &AppState, name: &str, value: &str, path: &str, max_age: u64) -> HeaderValue {
    let secure = if s.auth().cfg.secure_cookies { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"))
        .expect("cookie characters")
}

/// Starts a session and returns the response headers (cookie) and body.
async fn start_session(
    s: &AppState,
    name: &str,
    role: Role,
    lifetime: Duration,
    ip: ClientIp,
    headers: &HeaderMap,
    id_token: Option<String>,
) -> Result<(HeaderMap, Value), ApiError> {
    let sid = rr_auth::random_hex(32);
    let csrf = rr_auth::random_hex(16);
    let now = rr_core::time::now();
    let expires_at = now + lifetime.as_secs() as i64;
    s.runner
        .context()
        .db
        .create_session(&SessionRow {
            id_hash: token_hash(&sid),
            principal: name.to_string(),
            role: role.to_string(),
            csrf: csrf.clone(),
            created_at: now,
            expires_at,
            last_seen: now,
            ip: Some(ip.0.to_string()),
            user_agent: headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(|v| v.chars().take(200).collect()),
            id_token,
        })
        .await?;
    let mut h = HeaderMap::new();
    h.append(header::SET_COOKIE, cookie_header(s, SESSION_COOKIE, &sid, "/", lifetime.as_secs()));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok((h, json!({"principal": name, "role": role, "csrf": csrf, "expires_at": expires_at})))
}

/// Creates (or replaces) a personal token.
async fn personal_token(
    s: &AppState,
    owner: &str,
    role: Role,
    name: &str,
    expires_in: Option<&str>,
    default: Duration,
) -> Result<Value, ApiError> {
    if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        return Err(ApiError::bad("invalid token name"));
    }
    let max = s.auth().cfg.max_token_lifetime();
    let life = duration(expires_in, default.min(max), max)?;
    let expires_at = rr_core::time::now() + life.as_secs() as i64;
    let db = &s.runner.context().db;
    match db.delete_api_token_named(owner, name).await {
        Ok(()) | Err(DbError::NotFound(_)) => {}
        Err(e) => return Err(e.into()),
    }
    let (token, hash) = new_token();
    let id = db
        .create_api_token(&NewApiToken {
            name,
            token_hash: &hash,
            kind: "personal",
            owner,
            role: role.as_str(),
            repositories: None,
            expires_at: Some(expires_at),
            created_by: owner,
        })
        .await?;
    Ok(json!({"token": token, "id": id, "name": name, "principal": owner, "role": role, "expires_at": expires_at}))
}

/// A user without a role loses existing sessions and tokens.
async fn revoke_user(s: &AppState, name: &str) {
    let db = &s.runner.context().db;
    let sessions = db.delete_sessions_of(name).await.unwrap_or(0);
    let tokens = db.delete_api_tokens_of(name).await.unwrap_or(0);
    if sessions + tokens > 0 {
        warn!(principal = name, sessions, tokens, "user has no role any more; sessions and tokens revoked");
    }
}

// ------------------------------------------------------------- handlers

/// Login methods offered to this client (root only from its networks).
async fn providers(State(s): State<AppState>, Extension(ip): Extension<ClientIp>) -> Json<Value> {
    Json(json!({
        "root": s.auth().root_allowed(ip.0),
        "ldap": s.auth().ldap.is_some(),
        "oidc": s.auth().oidc.as_ref().map(|o| json!({"display_name": o.display_name(), "login": "/api/v1/auth/oidc/login"})),
    }))
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
    /// CLI login: return a personal token instead of a session.
    #[serde(default)]
    token: Option<TokenRequest>,
}

#[derive(Deserialize)]
struct TokenRequest {
    name: String,
    #[serde(default)]
    expires_in: Option<String>,
}

async fn login(
    State(s): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Result<Response, ApiError> {
    let username = body.username.trim().to_string();
    let keys = [format!("user:{}", username.to_lowercase()), format!("ip:{}", ip.0)];
    let keys: [&str; 2] = [&keys[0], &keys[1]];
    if let Err(wait) = s.auth().limiter.check(&keys) {
        auth_audit(&s, &username, "auth.login.locked", ip, json!({})).await;
        let secs = wait.as_secs() + 1;
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, secs.to_string())],
            Json(json!({"error": format!("too many failed logins; try again in {secs} s")})),
        )
            .into_response());
    }

    if username == "root" {
        return root_login(&s, ip, &headers, &keys, body).await;
    }

    let Some(ldap) = &s.auth().ldap else {
        s.auth().limiter.failed(&keys);
        auth_audit(&s, &username, "auth.login.failed", ip, json!({"method": "password", "reason": "no LDAP"})).await;
        return Err(invalid_login());
    };
    let user = match ldap.authenticate(&username, &body.password).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            s.auth().limiter.failed(&keys);
            auth_audit(&s, &username, "auth.login.failed", ip, json!({"method": "ldap"})).await;
            return Err(invalid_login());
        }
        Err(LdapError::Unavailable(e)) => {
            warn!("LDAP login of {username}: {e}");
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "the directory is unavailable".into()));
        }
        Err(e) => {
            warn!("LDAP login of {username}: {e}");
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("directory error: {e}")));
        }
    };
    s.auth().limiter.succeeded(&keys);
    let name = format!("ldap:{}", user.username);
    let Some(role) = user.role else {
        auth_audit(&s, &name, "auth.login.denied", ip, json!({"method": "ldap", "reason": "no role"})).await;
        revoke_user(&s, &name).await;
        return Err(ApiError(StatusCode::FORBIDDEN, "your groups grant no role in rustyrepo".into()));
    };
    if let Some(t) = &body.token {
        let v =
            personal_token(&s, &name, role, &t.name, t.expires_in.as_deref(), s.auth().cfg.session_lifetime()).await?;
        auth_audit(&s, &name, "auth.login", ip, json!({"method": "ldap", "role": role, "token": t.name})).await;
        return Ok(Json(v).into_response());
    }
    let (h, v) = start_session(&s, &name, role, s.auth().cfg.session_lifetime(), ip, &headers, None).await?;
    auth_audit(&s, &name, "auth.login", ip, json!({"method": "ldap", "role": role})).await;
    Ok((h, Json(v)).into_response())
}

async fn root_login(
    s: &AppState,
    ip: ClientIp,
    headers: &HeaderMap,
    keys: &[&str; 2],
    body: LoginBody,
) -> Result<Response, ApiError> {
    let db = &s.runner.context().db;
    let stored = db.local_password("root").await?;
    let hash = stored.clone().unwrap_or_else(|| rr_auth::dummy_hash().to_string());
    let password = body.password;
    let verified =
        tokio::task::spawn_blocking(move || rr_auth::verify_password(&hash, &password)).await.unwrap_or(false)
            && stored.is_some();
    let allowed = s.auth().root_allowed(ip.0);
    let (ok, reason) = match (verified, allowed, body.token.is_some()) {
        (_, false, _) => (false, "address not allowed"),
        (false, _, _) => (false, if stored.is_none() { "no root password set" } else { "wrong password" }),
        (true, _, true) => (false, "root cannot have API tokens"),
        (true, true, false) => (true, ""),
    };
    // Every root login attempt is a WARN event with an optional webhook.
    warn!(ip = %ip.0, success = ok, reason, "break-glass root login attempt");
    let details = json!({"method": "root", "success": ok, "reason": reason});
    auth_audit(s, "root", if ok { "root.login" } else { "root.login.failed" }, ip, details.clone()).await;
    if let Some(url) = &s.auth().cfg.root.webhook {
        rr_auth::notify_webhook(
            url,
            json!({"event": "root_login", "success": ok, "reason": reason, "ip": ip.0.to_string(),
                   "at": rr_core::time::now(), "host": s.runner.context().config().admin.listen.to_string()}),
        );
    }
    if !ok {
        // A correct password with a forbidden token request is no guess.
        // Attempts from networks root may not use count only against the
        // source address: otherwise anyone who reaches the admin listener
        // could keep the break-glass account locked.
        if !allowed {
            s.auth().limiter.failed(&keys[1..]);
        } else if !verified {
            s.auth().limiter.failed(keys);
        }
        return Err(match reason {
            "address not allowed" => ApiError(StatusCode::FORBIDDEN, "root is not allowed from this address".into()),
            "root cannot have API tokens" => ApiError::bad(reason),
            _ => invalid_login(),
        });
    }
    s.auth().limiter.succeeded(keys);
    let (h, v) = start_session(s, "root", Role::Admin, s.auth().cfg.root_session_lifetime(), ip, headers, None).await?;
    Ok((h, Json(v)).into_response())
}

async fn logout(State(s): State<AppState>, p: P, Extension(ip): Extension<ClientIp>) -> Result<Response, ApiError> {
    let p = principal(&p)?;
    let Some(sess) = &p.session else {
        return Err(ApiError::bad("not a session; delete the token instead"));
    };
    let row = s.runner.context().db.delete_session(&sess.id_hash).await?;
    auth_audit(&s, &p.name, "auth.logout", ip, json!({})).await;
    let mut logout_url = None;
    if p.kind == PrincipalKind::Oidc
        && let (Some(oidc), Some(base)) = (&s.auth().oidc, &s.auth().cfg.public_url)
    {
        logout_url = oidc.logout_url(row.and_then(|r| r.id_token).as_deref(), &format!("{base}/")).await;
    }
    let mut h = HeaderMap::new();
    h.append(header::SET_COOKIE, cookie_header(&s, SESSION_COOKIE, "", "/", 0));
    Ok((h, Json(json!({"logout_url": logout_url}))).into_response())
}

async fn me(p: P) -> ApiResult {
    let p = principal(&p)?;
    Ok(Json(json!({
        "principal": p.name,
        "kind": p.kind,
        "role": p.role,
        "repositories": p.repositories,
        "csrf": p.session.as_ref().map(|s| &s.csrf),
        "expires_at": p.session.as_ref().map(|s| s.expires_at),
        "break_glass": p.kind == PrincipalKind::Root,
    })))
}

fn oidc(s: &AppState) -> Result<std::sync::Arc<rr_auth::oidc::Oidc>, ApiError> {
    s.auth().oidc.clone().ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "OIDC login is not configured".into()))
}

fn oidc_error(e: OidcError) -> ApiError {
    match e {
        OidcError::Unavailable(m) => {
            warn!("OIDC: {m}");
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "the identity provider is unavailable".into())
        }
        OidcError::Rejected(m) => ApiError(StatusCode::UNAUTHORIZED, m),
        OidcError::Config(m) => {
            warn!("OIDC: {m}");
            ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("OIDC configuration: {m}"))
        }
    }
}

/// Local redirect targets only.
fn safe_return_to(r: Option<&str>) -> String {
    match r {
        Some(r) if r.starts_with('/') && !r.starts_with("//") && !r.contains('\\') && !r.contains("://") => {
            r.to_string()
        }
        _ => "/".into(),
    }
}

#[derive(Deserialize)]
struct OidcLoginQuery {
    return_to: Option<String>,
}

async fn oidc_login(State(s): State<AppState>, Query(q): Query<OidcLoginQuery>) -> Result<Response, ApiError> {
    let req = oidc(&s)?.authorize().await.map_err(oidc_error)?;
    s.auth().purge_pending();
    s.auth().pending.lock().unwrap().insert(
        req.state.clone(),
        PendingLogin {
            nonce: req.nonce,
            verifier: req.verifier,
            return_to: safe_return_to(q.return_to.as_deref()),
            created: Instant::now(),
        },
    );
    let mut h = HeaderMap::new();
    // Binds the login to this browser (login CSRF).
    h.append(header::SET_COOKIE, cookie_header(&s, OIDC_COOKIE, &req.state, "/api/v1/auth/oidc", 600));
    h.insert(header::LOCATION, HeaderValue::from_str(&req.url).map_err(|e| ApiError::bad(e.to_string()))?);
    Ok((StatusCode::FOUND, h).into_response())
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// Browsers get errors as a redirect to the UI's login page.
async fn oidc_callback(
    State(s): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let browser = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).is_some_and(|a| a.contains("text/html"));
    match oidc_callback_inner(&s, ip, &headers, q).await {
        Ok(r) => r,
        Err(e) if browser => {
            let msg = percent_encoding::utf8_percent_encode(&e.1, percent_encoding::NON_ALPHANUMERIC);
            let mut h = HeaderMap::new();
            h.insert(header::LOCATION, HeaderValue::from_str(&format!("/ui/#/login?error={msg}")).expect("encoded"));
            (StatusCode::SEE_OTHER, h).into_response()
        }
        Err(e) => e.into_response(),
    }
}

async fn oidc_callback_inner(
    s: &AppState,
    ip: ClientIp,
    headers: &HeaderMap,
    q: CallbackQuery,
) -> Result<Response, ApiError> {
    let s = s.clone();
    let oidc = oidc(&s)?;
    if let Some(e) = &q.error {
        let msg = format!("{e}: {}", q.error_description.as_deref().unwrap_or_default());
        auth_audit(&s, "-", "auth.login.failed", ip, json!({"method": "oidc", "reason": msg})).await;
        return Err(ApiError(StatusCode::UNAUTHORIZED, format!("identity provider: {msg}")));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return Err(ApiError::bad("missing code or state"));
    };
    let bound = crate::auth::cookie(headers, OIDC_COOKIE)
        .is_some_and(|c| rr_auth::constant_time_eq(c.as_bytes(), state.as_bytes()));
    let pending = s.auth().pending.lock().unwrap().remove(&state);
    let Some(pending) = pending.filter(|p| bound && p.created.elapsed() < Duration::from_secs(600)) else {
        return Err(ApiError(StatusCode::BAD_REQUEST, "unknown or expired login; start again".into()));
    };
    let user = match oidc.exchange(&code, &pending.verifier, &pending.nonce).await {
        Ok(u) => u,
        Err(e) => {
            auth_audit(&s, "-", "auth.login.failed", ip, json!({"method": "oidc", "reason": e.to_string()})).await;
            return Err(oidc_error(e));
        }
    };
    let (name, role) = oidc_role(&s, &user, ip).await?;
    let (mut h, _) =
        start_session(&s, &name, role, s.auth().cfg.session_lifetime(), ip, headers, Some(user.id_token)).await?;
    auth_audit(&s, &name, "auth.login", ip, json!({"method": "oidc", "role": role})).await;
    h.append(header::SET_COOKIE, cookie_header(&s, OIDC_COOKIE, "", "/api/v1/auth/oidc", 0));
    h.insert(header::LOCATION, HeaderValue::from_str(&pending.return_to).expect("checked path"));
    Ok((StatusCode::FOUND, h).into_response())
}

async fn oidc_role(s: &AppState, user: &OidcUser, ip: ClientIp) -> Result<(String, Role), ApiError> {
    let name = format!("oidc:{}", user.username);
    match user.role {
        Some(r) => Ok((name, r)),
        None => {
            auth_audit(
                s,
                &name,
                "auth.login.denied",
                ip,
                json!({"method": "oidc", "reason": "no role", "groups": user.groups}),
            )
            .await;
            revoke_user(s, &name).await;
            Err(ApiError(StatusCode::FORBIDDEN, "your groups grant no role in rustyrepo".into()))
        }
    }
}

#[derive(Deserialize, Default)]
struct DeviceStart {
    #[serde(default)]
    token_name: Option<String>,
}

async fn device_start(State(s): State<AppState>, body: Option<Json<DeviceStart>>) -> ApiResult {
    let d = oidc(&s)?.device_start().await.map_err(oidc_error)?;
    let handle = rr_auth::random_hex(16);
    s.auth().purge_pending();
    s.auth().devices.lock().unwrap().insert(
        handle.clone(),
        PendingDevice {
            device_code: d.device_code,
            verifier: d.verifier,
            token_name: body.and_then(|b| b.0.token_name).unwrap_or_else(|| "cli".into()),
            created: Instant::now(),
            expires_in: d.expires_in,
        },
    );
    Ok(Json(json!({
        "handle": handle, "user_code": d.user_code, "verification_uri": d.verification_uri,
        "verification_uri_complete": d.verification_uri_complete, "interval": d.interval, "expires_in": d.expires_in,
    })))
}

#[derive(Deserialize)]
struct DevicePollBody {
    handle: String,
}

async fn device_poll(
    State(s): State<AppState>,
    Extension(ip): Extension<ClientIp>,
    Json(b): Json<DevicePollBody>,
) -> Result<Response, ApiError> {
    let oidc = oidc(&s)?;
    let (code, verifier, token_name) = {
        let auth = s.auth();
        let devices = auth.devices.lock().unwrap();
        let d = devices
            .get(&b.handle)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "unknown or expired device login".into()))?;
        (d.device_code.clone(), d.verifier.clone(), d.token_name.clone())
    };
    let user = match oidc.device_poll(&code, &verifier).await.map_err(oidc_error)? {
        DevicePoll::Pending => return Ok((StatusCode::ACCEPTED, Json(json!({"status": "pending"}))).into_response()),
        DevicePoll::SlowDown => return Ok((StatusCode::ACCEPTED, Json(json!({"status": "slow_down"}))).into_response()),
        DevicePoll::Done(u) => u,
    };
    s.auth().devices.lock().unwrap().remove(&b.handle);
    let (name, role) = oidc_role(&s, &user, ip).await?;
    let v = personal_token(&s, &name, role, &token_name, None, s.auth().cfg.session_lifetime()).await?;
    auth_audit(&s, &name, "auth.login", ip, json!({"method": "oidc-device", "role": role, "token": token_name})).await;
    Ok(Json(v).into_response())
}

async fn my_tokens(State(s): State<AppState>, p: P) -> ApiResult {
    let p = principal(&p)?;
    Ok(to_json(&s.runner.context().db.api_tokens(Some(&p.name)).await?))
}

#[derive(Deserialize)]
struct NewPersonalToken {
    name: String,
    #[serde(default)]
    expires_in: Option<String>,
    #[serde(default)]
    role: Option<Role>,
}

async fn create_my_token(
    State(s): State<AppState>,
    p: P,
    Extension(a): Extension<Actor>,
    Json(b): Json<NewPersonalToken>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let p = principal(&p)?;
    let role = b.role.unwrap_or(p.role);
    if role > p.role {
        return Err(ApiError(StatusCode::FORBIDDEN, format!("a token cannot have more than your role ({})", p.role)));
    }
    let v =
        personal_token(&s, &p.name, role, &b.name, b.expires_in.as_deref(), Duration::from_secs(30 * 86_400)).await?;
    audit_log(&s, &a, "token.create", Some(&b.name), json!({"kind": "personal", "role": role})).await;
    Ok((StatusCode::CREATED, Json(v)))
}

async fn delete_my_token(
    State(s): State<AppState>,
    p: P,
    Extension(a): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let p = principal(&p)?;
    let db = &s.runner.context().db;
    match db.api_token(id).await {
        Ok(t) if t.owner == p.name => {}
        Ok(_) | Err(DbError::NotFound(_)) => {
            return Err(ApiError(StatusCode::NOT_FOUND, format!("API token #{id} not found")));
        }
        Err(e) => return Err(e.into()),
    }
    db.delete_api_token(id).await?;
    audit_log(&s, &a, "token.delete", Some(&format!("#{id}")), json!({})).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn tokens(State(s): State<AppState>) -> ApiResult {
    Ok(to_json(&s.runner.context().db.api_tokens(None).await?))
}

#[derive(Deserialize)]
struct NewServiceToken {
    name: String,
    role: Role,
    #[serde(default)]
    repositories: Option<Vec<String>>,
    #[serde(default)]
    expires_in: Option<String>,
}

async fn create_service_token(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Json(b): Json<NewServiceToken>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let v = create_service(&s, &a.0, &b.name, b.role, b.repositories.as_deref(), b.expires_in.as_deref()).await?;
    audit_log(
        &s,
        &a,
        "token.create",
        Some(&b.name),
        json!({"kind": "service", "role": b.role, "repositories": b.repositories}),
    )
    .await;
    Ok((StatusCode::CREATED, Json(v)))
}

/// Creates a service-account token (API and CLI).
pub async fn create_service(
    s: &AppState,
    created_by: &str,
    name: &str,
    role: Role,
    repositories: Option<&[String]>,
    expires_in: Option<&str>,
) -> Result<Value, ApiError> {
    if name.is_empty() || name.len() > 64 || name.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ApiError::bad("invalid token name"));
    }
    let db = &s.runner.context().db;
    for r in repositories.unwrap_or_default() {
        db.repository(r).await?;
    }
    let expires_at = match expires_in {
        Some(e) => Some(
            rr_core::time::now()
                + rr_core::time::parse_duration(e)
                    .ok_or_else(|| ApiError::bad(format!("invalid duration {e:?}")))?
                    .as_secs() as i64,
        ),
        None => None,
    };
    let (token, hash) = new_token();
    let id = db
        .create_api_token(&NewApiToken {
            name,
            token_hash: &hash,
            kind: "service",
            owner: "",
            role: role.as_str(),
            repositories,
            expires_at,
            created_by,
        })
        .await?;
    Ok(
        json!({"token": token, "id": id, "name": name, "role": role, "repositories": repositories, "expires_at": expires_at}),
    )
}

async fn delete_token(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let db = &s.runner.context().db;
    let t = db.api_token(id).await?;
    db.delete_api_token(id).await?;
    audit_log(&s, &a, "token.delete", Some(&t.name), json!({"owner": t.owner})).await;
    Ok(StatusCode::NO_CONTENT)
}

async fn content_users(State(s): State<AppState>) -> ApiResult {
    let users = s.runner.context().db.content_users().await?;
    Ok(Json(json!(users.into_iter().map(|(n, _)| n).collect::<Vec<_>>())))
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

async fn set_content_user(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
    Json(b): Json<PasswordBody>,
) -> Result<StatusCode, ApiError> {
    rr_core::model::validate_name(&name).map_err(ApiError::bad)?;
    if b.password.chars().count() < 8 {
        return Err(ApiError::bad("the password needs at least 8 characters"));
    }
    let hash = tokio::task::spawn_blocking(move || rr_auth::hash_password(&b.password))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    s.runner.context().db.set_content_user(&name, &hash).await?;
    audit_log(&s, &a, "content-user.set", Some(&name), json!({})).await;
    s.reload_access().await;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_content_user(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.runner.context().db.delete_content_user(&name).await?;
    audit_log(&s, &a, "content-user.delete", Some(&name), json!({})).await;
    s.reload_access().await;
    Ok(StatusCode::NO_CONTENT)
}

async fn sessions(State(s): State<AppState>) -> ApiResult {
    Ok(to_json(&s.runner.context().db.sessions().await?))
}

#[derive(Deserialize)]
struct EndSessions {
    principal: String,
}

/// Ends all sessions of a principal (and revokes their personal tokens).
async fn end_sessions(
    State(s): State<AppState>,
    Extension(a): Extension<Actor>,
    Query(q): Query<EndSessions>,
) -> ApiResult {
    let db = &s.runner.context().db;
    let sessions = db.delete_sessions_of(&q.principal).await?;
    let tokens = db.delete_api_tokens_of(&q.principal).await?;
    audit_log(&s, &a, "sessions.end", Some(&q.principal), json!({"sessions": sessions, "tokens": tokens})).await;
    Ok(Json(json!({"sessions": sessions, "tokens": tokens})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_is_local() {
        assert_eq!(safe_return_to(Some("/repos?x=1")), "/repos?x=1");
        for bad in ["//evil.example", "https://evil.example/", "/\\evil", "evil", "/x?u=https://evil"] {
            assert_eq!(safe_return_to(Some(bad)), "/", "{bad}");
        }
        assert_eq!(safe_return_to(None), "/");
    }
}
