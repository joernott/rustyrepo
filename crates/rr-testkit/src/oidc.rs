//! A mock OpenID Connect provider: discovery, JWKS, authorization endpoint
//! (redirects immediately, as if the user had logged in), token endpoint
//! (authorization code with PKCE, device code), device authorization and
//! userinfo. Tokens are signed by a caller-supplied function, so this crate
//! does not depend on a JWT implementation.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{Value, json};

pub type SignFn = Box<dyn Fn(&Value) -> String + Send + Sync>;

/// Mutable behaviour of the provider.
pub struct IdpState {
    pub base: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub sign: SignFn,
    /// JWKS document (`{"keys": [...]}`).
    pub jwks: Value,
    pub username: String,
    pub groups: Value,
    /// Put groups into userinfo instead of the ID token.
    pub groups_in_userinfo: bool,
    /// Polls answered with `authorization_pending` before success.
    pub device_pending_polls: u32,
    device_polls: u32,
    codes: HashMap<String, (String, String)>,
    device_challenge: Option<String>,
}

pub struct MockIdp {
    pub url: String,
    pub state: Arc<Mutex<IdpState>>,
}

type S = Arc<Mutex<IdpState>>;

fn sha256_b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data))
}

async fn discovery(State(s): State<S>) -> Json<Value> {
    let b = s.lock().unwrap().base.clone();
    Json(json!({
        "issuer": b, "authorization_endpoint": format!("{b}/authorize"), "token_endpoint": format!("{b}/token"),
        "jwks_uri": format!("{b}/jwks"), "userinfo_endpoint": format!("{b}/userinfo"),
        "end_session_endpoint": format!("{b}/logout"), "device_authorization_endpoint": format!("{b}/device"),
    }))
}

async fn jwks_handler(State(s): State<S>) -> Json<Value> {
    Json(s.lock().unwrap().jwks.clone())
}

async fn authorize(State(s): State<S>, Query(q): Query<HashMap<String, String>>) -> Response {
    if q.get("response_type").map(String::as_str) != Some("code")
        || q.get("code_challenge_method").map(String::as_str) != Some("S256")
    {
        return (StatusCode::BAD_REQUEST, "bad authorization request").into_response();
    }
    let code = format!("code-{}", q["state"]);
    s.lock().unwrap().codes.insert(code.clone(), (q["nonce"].clone(), q["code_challenge"].clone()));
    let to = format!("{}?code={code}&state={}", q["redirect_uri"], q["state"]);
    (StatusCode::FOUND, [(header::LOCATION, to)]).into_response()
}

fn id_token(i: &IdpState, nonce: Option<&str>) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut c = json!({"iss": i.base, "aud": i.client_id, "sub": format!("sub-{}", i.username), "exp": now + 300,
                       "iat": now, "preferred_username": i.username});
    if let Some(n) = nonce {
        c["nonce"] = json!(n);
    }
    if !i.groups_in_userinfo {
        c["groups"] = i.groups.clone();
    }
    (i.sign)(&c)
}

fn oauth_error(e: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": e}))).into_response()
}

async fn token(State(s): State<S>, Form(f): Form<HashMap<String, String>>) -> Response {
    let mut i = s.lock().unwrap();
    if f.get("client_id") != Some(&i.client_id) || f.get("client_secret") != i.client_secret.as_ref() {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "invalid_client"}))).into_response();
    }
    match f.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            let Some((nonce, challenge)) = i.codes.remove(&f["code"]) else { return oauth_error("invalid_grant") };
            if sha256_b64url(f.get("code_verifier").map(String::as_bytes).unwrap_or_default()) != challenge {
                return oauth_error("invalid_grant");
            }
            Json(json!({"id_token": id_token(&i, Some(&nonce)), "access_token": "at-1", "token_type": "Bearer"}))
                .into_response()
        }
        Some("urn:ietf:params:oauth:grant-type:device_code") => {
            if f.get("device_code").map(String::as_str) != Some("dc-1") {
                return oauth_error("invalid_grant");
            }
            if let Some(c) = &i.device_challenge
                && sha256_b64url(f.get("code_verifier").map(String::as_bytes).unwrap_or_default()) != *c
            {
                return oauth_error("invalid_grant");
            }
            i.device_polls += 1;
            if i.device_polls <= i.device_pending_polls {
                return oauth_error("authorization_pending");
            }
            Json(json!({"id_token": id_token(&i, None), "access_token": "at-1"})).into_response()
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

async fn device(State(s): State<S>, Form(f): Form<HashMap<String, String>>) -> Response {
    if !f.get("scope").is_some_and(|s| s.split(' ').any(|x| x == "openid")) {
        return oauth_error("invalid_scope");
    }
    let b = {
        let mut i = s.lock().unwrap();
        i.device_challenge = f.get("code_challenge").cloned();
        i.base.clone()
    };
    Json(json!({"device_code": "dc-1", "user_code": "ABCD-EFGH", "verification_uri": format!("{b}/device-ui"),
                "expires_in": 600, "interval": 1}))
    .into_response()
}

async fn userinfo(State(s): State<S>, headers: HeaderMap) -> Response {
    if headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) != Some("Bearer at-1") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let i = s.lock().unwrap();
    Json(json!({"sub": format!("sub-{}", i.username), "groups": i.groups})).into_response()
}

impl MockIdp {
    pub async fn start(client_id: &str, client_secret: Option<&str>, sign: SignFn, jwks: Value) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(IdpState {
            base: base.clone(),
            client_id: client_id.into(),
            client_secret: client_secret.map(String::from),
            sign,
            jwks,
            username: "alice".into(),
            groups: json!([]),
            groups_in_userinfo: false,
            device_pending_polls: 1,
            device_polls: 0,
            codes: HashMap::new(),
            device_challenge: None,
        }));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks_handler))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/device", post(device))
            .route("/userinfo", get(userinfo))
            .with_state(state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url: base, state }
    }

    pub fn set_user(&self, username: &str, groups: Value) {
        let mut i = self.state.lock().unwrap();
        i.username = username.into();
        i.groups = groups;
        i.device_polls = 0;
    }
}
