//! OpenID Connect relying party: discovery, Authorization Code flow with
//! PKCE (S256), ID token validation, role mapping from a claim, device
//! authorization grant (CLI login) and RP-initiated logout.
//!
//! The provider's metadata and keys are fetched lazily and cached for an
//! hour. If the provider is unreachable, OIDC logins fail with
//! [`OidcError::Unavailable`] while everything else keeps working.

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use rr_core::auth_config::OidcConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::jwt::{self, JwkSet, JwtError};
use crate::{Role, map_role, random_b64};

const META_TTL: Duration = Duration::from_secs(3600);
/// Allowed clock difference to the provider.
const LEEWAY: i64 = 60;

#[derive(Debug, thiserror::Error)]
pub enum OidcError {
    #[error("identity provider unavailable: {0}")]
    Unavailable(String),
    #[error("login rejected: {0}")]
    Rejected(String),
    #[error("OIDC configuration: {0}")]
    Config(String),
}

/// Provider metadata (subset of OpenID Connect Discovery 1.0).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
    #[serde(default)]
    pub device_authorization_endpoint: Option<String>,
}

#[derive(Debug)]
struct Meta {
    disc: Discovery,
    jwks: JwkSet,
    fetched: Instant,
}

/// Start of a browser login: send the user to `url`, keep the rest
/// server-side until the callback.
#[derive(Debug, Clone)]
pub struct AuthRequest {
    pub url: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
}

/// A logged-in OIDC user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcUser {
    pub username: String,
    pub subject: String,
    pub groups: Vec<String>,
    /// `None`: no group grants a role.
    pub role: Option<Role>,
    pub id_token: String,
}

/// Device authorization response, shown to the CLI user.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DeviceAuth {
    pub device_code: String,
    /// PKCE verifier for the polls (ours, not from the provider).
    #[serde(skip)]
    pub verifier: String,
    pub user_code: String,
    pub verification_uri: String,
    #[serde(default)]
    pub verification_uri_complete: Option<String>,
    pub expires_in: u64,
    #[serde(default = "default_interval")]
    pub interval: u64,
}

fn default_interval() -> u64 {
    5
}

#[derive(Debug)]
pub enum DevicePoll {
    Pending,
    SlowDown,
    Done(OidcUser),
}

#[derive(Deserialize)]
struct TokenResponse {
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

pub struct Oidc {
    cfg: OidcConfig,
    redirect_uri: String,
    secret: Option<String>,
    http: reqwest::Client,
    meta: RwLock<Option<Arc<Meta>>>,
}

impl std::fmt::Debug for Oidc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Oidc").field("issuer", &self.cfg.issuer).field("client_id", &self.cfg.client_id).finish()
    }
}

fn trim_slash(s: &str) -> &str {
    s.strip_suffix('/').unwrap_or(s)
}

/// Group names from the configuration and from the provider are equal
/// when they match exactly or apart from a leading `/` (Keycloak paths).
pub fn group_matches(configured: &str, actual: &str) -> bool {
    configured == actual || configured.trim_start_matches('/') == actual.trim_start_matches('/')
}

/// A claim by dotted path; strings and arrays of strings.
fn claim_strings(claims: &Value, path: &str) -> Option<Vec<String>> {
    let mut v = claims;
    for part in path.split('.') {
        v = v.get(part)?;
    }
    match v {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => Some(a.iter().filter_map(|x| x.as_str().map(String::from)).collect()),
        _ => None,
    }
}

impl Oidc {
    /// `public_url`: base URL of the admin listener; the redirect URI is
    /// `<public_url>/api/v1/auth/oidc/callback`.
    pub fn new(cfg: &OidcConfig, public_url: &str, user_agent: &str) -> Result<Self, OidcError> {
        rr_fetch::http::init_crypto();
        let secret = match &cfg.client_secret_file {
            Some(p) => Some(
                std::fs::read_to_string(p)
                    .map_err(|e| OidcError::Config(format!("{}: {e}", p.display())))?
                    .trim()
                    .to_string(),
            ),
            None => None,
        };
        let mut b = reqwest::Client::builder()
            .user_agent(user_agent)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(ca) = &cfg.ca_file {
            let pem = std::fs::read(ca).map_err(|e| OidcError::Config(format!("{}: {e}", ca.display())))?;
            for c in reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| OidcError::Config(e.to_string()))? {
                b = b.add_root_certificate(c);
            }
        }
        Ok(Self {
            cfg: cfg.clone(),
            redirect_uri: format!("{}/api/v1/auth/oidc/callback", trim_slash(public_url)),
            secret,
            http: b.build().map_err(|e| OidcError::Config(e.to_string()))?,
            meta: RwLock::new(None),
        })
    }

    pub fn display_name(&self) -> &str {
        &self.cfg.display_name
    }

    pub fn redirect_uri(&self) -> &str {
        &self.redirect_uri
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, OidcError> {
        let r = self.http.get(url).send().await.map_err(|e| OidcError::Unavailable(format!("{url}: {e}")))?;
        if !r.status().is_success() {
            return Err(OidcError::Unavailable(format!("{url}: HTTP {}", r.status())));
        }
        r.json().await.map_err(|e| OidcError::Unavailable(format!("{url}: {e}")))
    }

    async fn fetch_meta(&self) -> Result<Meta, OidcError> {
        let url = format!("{}/.well-known/openid-configuration", trim_slash(&self.cfg.issuer));
        let disc: Discovery = self.get_json(&url).await?;
        if trim_slash(&disc.issuer) != trim_slash(&self.cfg.issuer) {
            return Err(OidcError::Config(format!(
                "provider issuer {:?} differs from the configured {:?}",
                disc.issuer, self.cfg.issuer
            )));
        }
        let jwks: JwkSet = self.get_json(&disc.jwks_uri).await?;
        Ok(Meta { disc, jwks, fetched: Instant::now() })
    }

    /// Cached metadata; fetched when missing, older than an hour or
    /// `refresh` (unknown signing key). A stale copy is used if the
    /// provider cannot be reached.
    async fn meta(&self, refresh: bool) -> Result<Arc<Meta>, OidcError> {
        let cached = self.meta.read().await.clone();
        if let Some(m) = &cached
            && !refresh
            && m.fetched.elapsed() < META_TTL
        {
            return Ok(m.clone());
        }
        let mut slot = self.meta.write().await;
        // Another task may have refreshed meanwhile.
        if let Some(m) = slot.as_ref()
            && cached.as_ref().is_none_or(|c| !Arc::ptr_eq(c, m))
        {
            return Ok(m.clone());
        }
        match self.fetch_meta().await {
            Ok(m) => {
                let m = Arc::new(m);
                *slot = Some(m.clone());
                Ok(m)
            }
            Err(e) => match cached {
                Some(stale) if !matches!(e, OidcError::Config(_)) => {
                    tracing::warn!(error = %e, "OIDC: using cached provider metadata");
                    Ok(stale)
                }
                _ => Err(e),
            },
        }
    }

    /// Whether the provider's metadata can be loaded.
    pub async fn ready(&self) -> Result<(), OidcError> {
        self.meta(false).await.map(|_| ())
    }

    /// Builds the authorization URL for a browser login.
    pub async fn authorize(&self) -> Result<AuthRequest, OidcError> {
        let meta = self.meta(false).await?;
        let (state, nonce, verifier) = (random_b64(24), random_b64(24), random_b64(32));
        let challenge = pkce_challenge(&verifier);
        let scope = self.cfg.scopes.join(" ");
        let url = Url::parse_with_params(
            &meta.disc.authorization_endpoint,
            &[
                ("response_type", "code"),
                ("client_id", &self.cfg.client_id),
                ("redirect_uri", &self.redirect_uri),
                ("scope", &scope),
                ("state", &state),
                ("nonce", &nonce),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )
        .map_err(|e| OidcError::Config(format!("authorization_endpoint: {e}")))?;
        Ok(AuthRequest { url: url.into(), state, nonce, verifier })
    }

    async fn token_request(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> Result<Result<TokenResponse, ErrorResponse>, OidcError> {
        let mut form: Vec<(&str, &str)> = form.to_vec();
        form.push(("client_id", &self.cfg.client_id));
        if let Some(s) = &self.secret {
            form.push(("client_secret", s));
        }
        let r =
            self.http.post(url).form(&form).send().await.map_err(|e| OidcError::Unavailable(format!("{url}: {e}")))?;
        let status = r.status();
        let body = r.bytes().await.map_err(|e| OidcError::Unavailable(format!("{url}: {e}")))?;
        if status.is_success() {
            return serde_json::from_slice(&body)
                .map(Ok)
                .map_err(|e| OidcError::Rejected(format!("token response: {e}")));
        }
        match serde_json::from_slice::<ErrorResponse>(&body) {
            Ok(e) if status.is_client_error() => Ok(Err(e)),
            _ => Err(OidcError::Unavailable(format!("{url}: HTTP {status}"))),
        }
    }

    /// Finishes a browser login (callback with `code`).
    pub async fn exchange(&self, code: &str, verifier: &str, nonce: &str) -> Result<OidcUser, OidcError> {
        let meta = self.meta(false).await?;
        let t = self
            .token_request(
                &meta.disc.token_endpoint,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &self.redirect_uri),
                    ("code_verifier", verifier),
                ],
            )
            .await?
            .map_err(|e| OidcError::Rejected(format!("{}: {}", e.error, e.error_description.unwrap_or_default())))?;
        self.user(t, Some(nonce)).await
    }

    /// Starts a device authorization (CLI login).
    pub async fn device_start(&self) -> Result<DeviceAuth, OidcError> {
        let meta = self.meta(false).await?;
        let Some(url) = &meta.disc.device_authorization_endpoint else {
            return Err(OidcError::Rejected("the identity provider does not support device login".into()));
        };
        let scope = self.cfg.scopes.join(" ");
        // PKCE also for the device grant (required by some providers when
        // the client enforces it, e.g. Keycloak).
        let verifier = random_b64(32);
        let challenge = pkce_challenge(&verifier);
        let mut form = vec![
            ("client_id", self.cfg.client_id.as_str()),
            ("scope", scope.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];
        if let Some(s) = &self.secret {
            form.push(("client_secret", s));
        }
        let r = self.http.post(url).form(&form).send().await.map_err(|e| OidcError::Unavailable(e.to_string()))?;
        if !r.status().is_success() {
            let status = r.status();
            let e: Option<ErrorResponse> = r.json().await.ok();
            return Err(OidcError::Rejected(format!(
                "device authorization: HTTP {status} {}",
                e.map(|e| e.error).unwrap_or_default()
            )));
        }
        let mut d: DeviceAuth =
            r.json().await.map_err(|e| OidcError::Rejected(format!("device authorization response: {e}")))?;
        d.verifier = verifier;
        Ok(d)
    }

    pub async fn device_poll(&self, device_code: &str, verifier: &str) -> Result<DevicePoll, OidcError> {
        let meta = self.meta(false).await?;
        let r = self
            .token_request(
                &meta.disc.token_endpoint,
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", device_code),
                    ("code_verifier", verifier),
                ],
            )
            .await?;
        match r {
            Ok(t) => Ok(DevicePoll::Done(self.user(t, None).await?)),
            Err(e) if e.error == "authorization_pending" => Ok(DevicePoll::Pending),
            Err(e) if e.error == "slow_down" => Ok(DevicePoll::SlowDown),
            Err(e) => Err(OidcError::Rejected(format!("{}: {}", e.error, e.error_description.unwrap_or_default()))),
        }
    }

    async fn user(&self, t: TokenResponse, nonce: Option<&str>) -> Result<OidcUser, OidcError> {
        let id_token = t.id_token.ok_or_else(|| OidcError::Rejected("no id_token in the token response".into()))?;
        let claims = self.validate(&id_token, nonce).await?;
        let subject = claims["sub"].as_str().ok_or_else(|| OidcError::Rejected("id_token without sub".into()))?;
        let username = claims.get(&self.cfg.username_claim).and_then(Value::as_str).unwrap_or(subject).to_string();
        let mut groups = claim_strings(&claims, &self.cfg.roles_claim);
        // Some providers put groups only into the userinfo response.
        if groups.is_none()
            && let (Some(at), Some(ui)) = (&t.access_token, self.meta(false).await?.disc.userinfo_endpoint.clone())
        {
            let r =
                self.http.get(&ui).bearer_auth(at).send().await.map_err(|e| OidcError::Unavailable(e.to_string()))?;
            if r.status().is_success() {
                let info: Value = r.json().await.map_err(|e| OidcError::Rejected(format!("userinfo: {e}")))?;
                if info["sub"].as_str() != Some(subject) {
                    return Err(OidcError::Rejected("userinfo sub does not match the id_token".into()));
                }
                groups = claim_strings(&info, &self.cfg.roles_claim);
            }
        }
        let groups = groups.unwrap_or_default();
        let role = map_role(&self.cfg.roles, groups.iter().map(String::as_str), group_matches);
        Ok(OidcUser { username, subject: subject.to_string(), groups, role, id_token })
    }

    /// Verifies signature and claims of an ID token.
    pub async fn validate(&self, id_token: &str, nonce: Option<&str>) -> Result<Value, OidcError> {
        let mut meta = self.meta(false).await?;
        let claims = match jwt::verify(id_token, &meta.jwks) {
            Err(JwtError::UnknownKey(_)) => {
                // Key rotation: reload the key set once.
                meta = self.meta(true).await?;
                jwt::verify(id_token, &meta.jwks)
            }
            r => r,
        }
        .map_err(|e| OidcError::Rejected(format!("id_token: {e}")))?;
        check_claims(&claims, &meta.disc.issuer, &self.cfg.client_id, nonce, rr_core::time::now())?;
        Ok(claims)
    }

    /// URL that ends the session at the provider, if it supports that.
    /// Uses cached metadata only.
    pub async fn logout_url(&self, id_token: Option<&str>, after: &str) -> Option<String> {
        let meta = self.meta.read().await.clone()?;
        let end = meta.disc.end_session_endpoint.as_ref()?;
        let mut params = vec![("client_id", self.cfg.client_id.as_str()), ("post_logout_redirect_uri", after)];
        if let Some(t) = id_token {
            params.push(("id_token_hint", t));
        }
        Url::parse_with_params(end, &params).ok().map(String::from)
    }
}

/// S256 code challenge (RFC 7636).
fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, verifier.as_bytes()))
}

/// Claim checks of OpenID Connect Core 3.1.3.7.
pub fn check_claims(
    claims: &Value,
    issuer: &str,
    client_id: &str,
    nonce: Option<&str>,
    now: i64,
) -> Result<(), OidcError> {
    let reject = |m: &str| Err(OidcError::Rejected(format!("id_token: {m}")));
    if claims["iss"].as_str().map(trim_slash) != Some(trim_slash(issuer)) {
        return reject("wrong issuer");
    }
    let aud: Vec<&str> = match &claims["aud"] {
        Value::String(s) => vec![s.as_str()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    };
    if !aud.contains(&client_id) {
        return reject("not issued for this client");
    }
    if aud.len() > 1 && claims["azp"].as_str().is_some_and(|azp| azp != client_id) {
        return reject("wrong authorized party");
    }
    match claims["exp"].as_i64() {
        Some(exp) if exp + LEEWAY > now => {}
        _ => return reject("expired"),
    }
    if claims["iat"].as_i64().is_some_and(|iat| iat > now + LEEWAY) {
        return reject("issued in the future");
    }
    if let Some(n) = nonce
        && claims["nonce"].as_str() != Some(n)
    {
        return reject("nonce mismatch");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn claims() {
        let now = 1_000_000;
        let ok = json!({"iss": "https://idp/realms/x", "aud": "rr", "exp": now + 300, "iat": now, "nonce": "n1", "sub": "s"});
        assert!(check_claims(&ok, "https://idp/realms/x/", "rr", Some("n1"), now).is_ok());
        assert!(check_claims(&ok, "https://idp/realms/x", "rr", None, now).is_ok());
        let bad = |patch: Value| {
            let mut c = ok.clone();
            for (k, v) in patch.as_object().unwrap() {
                c[k] = v.clone();
            }
            check_claims(&c, "https://idp/realms/x", "rr", Some("n1"), now).is_err()
        };
        assert!(bad(json!({"iss": "https://evil"})));
        assert!(bad(json!({"aud": "other"})));
        assert!(bad(json!({"aud": ["other", "rr"], "azp": "other"})));
        assert!(!bad(json!({"aud": ["other", "rr"], "azp": "rr"})));
        assert!(bad(json!({"exp": now - 61})));
        assert!(!bad(json!({"exp": now - 30})));
        assert!(bad(json!({"exp": null})));
        assert!(bad(json!({"iat": now + 120})));
        assert!(bad(json!({"nonce": "other"})));
    }

    #[test]
    fn groups() {
        let c = json!({"groups": ["/rr-admins", "staff"], "realm_access": {"roles": ["viewer"]}, "one": "x"});
        assert_eq!(claim_strings(&c, "groups").unwrap(), ["/rr-admins", "staff"]);
        assert_eq!(claim_strings(&c, "realm_access.roles").unwrap(), ["viewer"]);
        assert_eq!(claim_strings(&c, "one").unwrap(), ["x"]);
        assert!(claim_strings(&c, "missing.path").is_none());
        assert!(group_matches("rr-admins", "/rr-admins") && group_matches("/a", "/a") && !group_matches("a", "b"));
    }
}
