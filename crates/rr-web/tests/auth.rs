//! Authentication and authorisation of the admin listener: route × role
//! matrix, root sessions with CSRF, lockout, root source networks, OIDC
//! browser and device login against a mock provider.

use std::sync::Arc;

use reqwest::{Method, StatusCode, header};
use rr_auth::Role;
use rr_auth::jwt::testing::Signer;
use rr_core::config::Config;
use rr_core::logging::JobLogs;
use rr_core::secrets::MasterKey;
use rr_jobs::JobRunner;
use rr_testkit::oidc::MockIdp;
use rr_web::auth::Access;
use rr_web::{AppState, Listener};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Daemon {
    _dir: tempfile::TempDir,
    admin: String,
    state: AppState,
    stop: CancellationToken,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn client() -> reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
    })
    .clone()
}

async fn start(auth_toml: &str) -> Daemon {
    let dir = tempfile::tempdir().unwrap();
    let mut config =
        Config { data_dir: dir.path().join("data"), master_key: dir.path().join("master.key"), ..Default::default() };
    config.content.listen = "127.0.0.1:0".parse().unwrap();
    config.admin.listen = "127.0.0.1:0".parse().unwrap();
    config.auth = toml::from_str(auth_toml).unwrap();
    config.auth.validate().unwrap();
    MasterKey::load_or_create(&config.master_key).unwrap();
    let ctx = Arc::new(rr_sync::Context::open(config).await.unwrap());
    let logs = JobLogs::new(&ctx.paths.job_logs);
    let toml = r#"
[[remote]]
name = "up"
type = "rpm"
url = "http://127.0.0.1:9/"

[[repository]]
name = "el9"
remotes = ["up"]
publications = [{ path = "el9", follow = "latest" }]

[[repository]]
name = "el8"
remotes = ["up"]
"#;
    rr_sync::apply::apply(&ctx, &rr_core::model::ApplyFile::parse(toml).unwrap(), false).await.unwrap();
    ctx.db.set_local_password("root", &rr_auth::hash_password("correct horse battery")).await.unwrap();
    let runner = JobRunner::new(ctx.clone(), logs);
    let state = AppState::new(runner.clone()).await.unwrap();
    let stop = CancellationToken::new();
    let a = Listener::bind("admin", &ctx.config().admin).await.unwrap();
    let admin = format!("http://{}", a.local_addr());
    tokio::spawn(a.serve(rr_web::admin_router(state.clone()), stop.clone()));
    Daemon { _dir: dir, admin, state, stop }
}

impl Daemon {
    async fn token(&self, name: &str, role: Role, repos: Option<&[String]>) -> String {
        let v = rr_web::auth_api::create_service(&self.state, "test", name, role, repos, None).await.unwrap();
        v["token"].as_str().unwrap().to_string()
    }

    fn req(&self, m: Method, path: &str) -> reqwest::RequestBuilder {
        client().request(m, format!("{}{path}", self.admin))
    }

    async fn login(&self, user: &str, pw: &str) -> reqwest::Response {
        self.req(Method::POST, "/api/v1/auth/login")
            .json(&json!({"username": user, "password": pw}))
            .send()
            .await
            .unwrap()
    }
}

/// `name=value` of a Set-Cookie header.
fn set_cookie(r: &reqwest::Response, name: &str) -> Option<String> {
    r.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .map(|v| v.split(';').next().unwrap().to_string())
}

fn concrete(path: &str) -> String {
    path.replace("{name}", "nope").replace("{id}", "999999").replace("{path}", "nope")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn route_role_matrix() {
    let d = start("").await;
    let el9 = vec!["el9".to_string()];
    let tokens = [
        (Role::Viewer, d.token("v", Role::Viewer, None).await),
        (Role::Operator, d.token("o", Role::Operator, None).await),
        (Role::Admin, d.token("a", Role::Admin, None).await),
    ];
    let scoped = d.token("scoped", Role::Operator, Some(&el9)).await;
    let blocked = [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN];
    let mut checked = 0;
    for (m, path, access) in rr_web::api::ROUTES {
        let method = Method::from_bytes(m.to_uppercase().as_bytes()).unwrap();
        let url = concrete(path);
        // Invalid bodies: handlers fail after authorisation, nothing changes.
        let send = |t: Option<&str>| {
            let mut r = d.req(method.clone(), &url).header(header::CONTENT_TYPE, "application/json").body("\"x\"");
            if let Some(t) = t {
                r = r.bearer_auth(t);
            }
            r.send()
        };
        let anon = send(None).await.unwrap().status();
        match access {
            Access::Public => assert!(!blocked.contains(&anon), "{m} {path} anonymous: {anon}"),
            _ => assert_eq!(anon, StatusCode::UNAUTHORIZED, "{m} {path} anonymous"),
        }
        for (role, token) in &tokens {
            let st = send(Some(token)).await.unwrap().status();
            let allowed = match access {
                Access::Public | Access::Authenticated => true,
                Access::Personal => false,
                Access::Role(r) => role >= r,
            };
            if allowed {
                assert!(!blocked.contains(&st), "{m} {path} as {role}: {st}");
            } else {
                assert_eq!(st, StatusCode::FORBIDDEN, "{m} {path} as {role}");
            }
            checked += 1;
        }
        // Repository-scoped token: nothing outside its scope.
        let st = send(Some(&scoped)).await.unwrap().status();
        if !matches!(access, Access::Public) && !matches!(*path, "/api/v1/status" | "/api/v1/auth/me") {
            assert_eq!(st, StatusCode::FORBIDDEN, "{m} {path} as scoped token");
        }
    }
    assert!(checked >= 150);

    // In scope.
    let r = d.req(Method::POST, "/api/v1/repositories/el9/sync").bearer_auth(&scoped).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let job = r.json::<Value>().await.unwrap()["job"].as_i64().unwrap();
    let r = d.req(Method::GET, &format!("/api/v1/jobs/{job}")).bearer_auth(&scoped).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = d.req(Method::POST, "/api/v1/repositories/el8/sync").bearer_auth(&scoped).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    // A lookaside repository outside the scope is refused as well.
    let r =
        d.req(Method::GET, "/api/v1/repositories/el9/closure?lookaside=el8").bearer_auth(&scoped).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert!(r.text().await.unwrap().contains("el8"));
    let me: Value =
        d.req(Method::GET, "/api/v1/auth/me").bearer_auth(&scoped).send().await.unwrap().json().await.unwrap();
    assert_eq!((me["principal"].as_str(), me["role"].as_str()), (Some("token:scoped"), Some("operator")));

    // Expired and unknown tokens.
    let (t, h) = rr_web::auth::new_token();
    d.state
        .runner
        .context()
        .db
        .create_api_token(&rr_db::NewApiToken {
            name: "old",
            token_hash: &h,
            kind: "service",
            owner: "",
            role: "admin",
            repositories: None,
            expires_at: Some(rr_core::time::now() - 1),
            created_by: "test",
        })
        .await
        .unwrap();
    for t in [t.as_str(), "rr_unknown"] {
        let r = d.req(Method::GET, "/api/v1/status").bearer_auth(t).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_session_csrf_logout_and_lockout() {
    let d = start("max_failures = 3").await;
    // Wrong password, then the right one.
    assert_eq!(d.login("root", "wrong").await.status(), StatusCode::UNAUTHORIZED);
    let r = d.login("root", "correct horse battery").await;
    assert_eq!(r.status(), StatusCode::OK);
    let cookie = set_cookie(&r, "rr_session").unwrap();
    let set = r.headers()[header::SET_COOKIE].to_str().unwrap().to_string();
    assert!(set.contains("HttpOnly") && set.contains("SameSite=Lax") && set.contains("Secure"), "{set}");
    // Root sessions follow `session_lifetime` (12 h) unless
    // `auth.root.session_lifetime` shortens them.
    let v: Value = r.json().await.unwrap();
    let left = v["expires_at"].as_i64().unwrap() - rr_core::time::now();
    assert!(left > 11 * 3600 && left <= 12 * 3600, "{left}");
    let csrf = v["csrf"].as_str().unwrap().to_string();

    let me: Value = d
        .req(Method::GET, "/api/v1/auth/me")
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((me["principal"].as_str(), me["break_glass"].as_bool()), (Some("root"), Some(true)));

    // State changes need the CSRF header.
    let r = d.req(Method::POST, "/api/v1/maintenance/verify").header(header::COOKIE, &cookie).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = d
        .req(Method::POST, "/api/v1/maintenance/verify")
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);

    // Root has no personal tokens and cannot get one at login.
    let r = d
        .req(Method::POST, "/api/v1/auth/tokens")
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &csrf)
        .json(&json!({"name": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = d
        .req(Method::POST, "/api/v1/auth/login")
        .json(&json!({"username": "root", "password": "correct horse battery", "token": {"name": "x"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Logout ends the session.
    let r = d
        .req(Method::POST, "/api/v1/auth/logout")
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(set_cookie(&r, "rr_session").as_deref(), Some("rr_session="));
    let r = d.req(Method::GET, "/api/v1/auth/me").header(header::COOKIE, &cookie).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // Every root attempt is audited.
    let audit = d.state.runner.context().db.audit_entries(50).await.unwrap();
    let actions: Vec<&str> = audit.iter().filter(|a| a.actor == "root").map(|a| a.action.as_str()).collect();
    assert!(actions.contains(&"root.login") && actions.contains(&"root.login.failed"), "{actions:?}");

    // Password logins without LDAP fail; after 3 failures the user is locked.
    for _ in 0..3 {
        assert_eq!(d.login("bob", "pw").await.status(), StatusCode::UNAUTHORIZED);
    }
    let r = d.login("bob", "pw").await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers().contains_key(header::RETRY_AFTER));
    // The address is locked as well (3 failures from 127.0.0.1 + root's).
    assert_eq!(d.login("root", "correct horse battery").await.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn root_source_networks() {
    let d = start("root = { allow = [\"10.0.0.0/8\"] }\ntrusted_proxies = [\"127.0.0.1/32\"]").await;
    // 127.0.0.1 is not allowed for root.
    assert_eq!(d.login("root", "correct horse battery").await.status(), StatusCode::FORBIDDEN);
    // Through the trusted proxy from an allowed address.
    let r = d
        .req(Method::POST, "/api/v1/auth/login")
        .header("X-Forwarded-For", "10.1.2.3")
        .json(&json!({"username": "root", "password": "correct horse battery"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let cookie = set_cookie(&r, "rr_session").unwrap();
    // The session cannot be used from elsewhere.
    let r = d.req(Method::GET, "/api/v1/auth/me").header(header::COOKIE, &cookie).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = d
        .req(Method::GET, "/api/v1/auth/me")
        .header(header::COOKIE, &cookie)
        .header("X-Forwarded-For", "10.1.2.3")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let audit = d.state.runner.context().db.audit_entries(10).await.unwrap();
    assert!(audit.iter().any(|a| a.action == "root.login.failed" && a.source.as_deref() == Some("127.0.0.1")));
}

const RSA: &[u8] = include_bytes!("../../rr-auth/tests/fixtures/rsa-test-key.pk8");

async fn oidc_daemon() -> (Daemon, MockIdp) {
    let signer = Arc::new(Signer::rsa("k1", RSA));
    let jwks = json!({"keys": [signer.jwk()]});
    let idp = MockIdp::start("rustyrepo", None, Box::new(move |c| signer.sign(c)), jwks).await;
    idp.set_user("alice", json!(["/rr-operators"]));
    let d = start(&format!(
        r#"
        public_url = "https://rr.test"
        [oidc]
        issuer = "{}"
        client_id = "rustyrepo"
        roles = {{ admin = ["rr-admins"], operator = ["rr-operators"], viewer = ["staff"] }}
        "#,
        idp.url
    ))
    .await;
    (d, idp)
}

/// Browser login: returns the session cookie and the redirect target.
async fn oidc_browser_login(d: &Daemon, return_to: &str) -> Result<(String, String), StatusCode> {
    let r = d.req(Method::GET, &format!("/api/v1/auth/oidc/login?return_to={return_to}")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    let binding = set_cookie(&r, "rr_oidc").unwrap();
    let to_idp = r.headers()[header::LOCATION].to_str().unwrap().to_string();
    let r = client().get(&to_idp).send().await.unwrap();
    let callback = r.headers()[header::LOCATION].to_str().unwrap().to_string();
    let path = callback.strip_prefix("https://rr.test").expect("redirect URI from public_url");
    let r = d.req(Method::GET, path).header(header::COOKIE, &binding).send().await.unwrap();
    if r.status() != StatusCode::FOUND {
        return Err(r.status());
    }
    let session = set_cookie(&r, "rr_session").unwrap();
    Ok((session, r.headers()[header::LOCATION].to_str().unwrap().to_string()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oidc_browser_and_device_login() {
    let (d, idp) = oidc_daemon().await;
    let p: Value = d.req(Method::GET, "/api/v1/auth/providers").send().await.unwrap().json().await.unwrap();
    assert_eq!(p["oidc"]["display_name"], "Single sign-on");

    let (cookie, to) = oidc_browser_login(&d, "/jobs").await.unwrap();
    assert_eq!(to, "/jobs");
    let me: Value = d
        .req(Method::GET, "/api/v1/auth/me")
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((me["principal"].as_str(), me["role"].as_str()), (Some("oidc:alice"), Some("operator")));
    let csrf = me["csrf"].as_str().unwrap().to_string();

    // Open redirects are refused.
    let (_, to) = oidc_browser_login(&d, "//evil.example/").await.unwrap();
    assert_eq!(to, "/");

    // The callback needs the binding cookie of the browser that started.
    let r = d.req(Method::GET, "/api/v1/auth/oidc/login").send().await.unwrap();
    let to_idp = r.headers()[header::LOCATION].to_str().unwrap().to_string();
    let r = client().get(&to_idp).send().await.unwrap();
    let path = r.headers()[header::LOCATION].to_str().unwrap().strip_prefix("https://rr.test").unwrap().to_string();
    assert_eq!(d.req(Method::GET, &path).send().await.unwrap().status(), StatusCode::BAD_REQUEST);

    // A personal token, at most the user's role.
    let mk = |role: &str| {
        d.req(Method::POST, "/api/v1/auth/tokens")
            .header(header::COOKIE, &cookie)
            .header("X-CSRF-Token", &csrf)
            .json(&json!({"name": "laptop", "expires_in": "7d", "role": role}))
            .send()
    };
    assert_eq!(mk("admin").await.unwrap().status(), StatusCode::FORBIDDEN);
    let r = mk("viewer").await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let personal = r.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string();
    let r = d.req(Method::POST, "/api/v1/maintenance/gc").bearer_auth(&personal).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let mine: Value =
        d.req(Method::GET, "/api/v1/auth/tokens").bearer_auth(&personal).send().await.unwrap().json().await.unwrap();
    assert_eq!(mine.as_array().unwrap().len(), 1);

    // Device login for the CLI.
    let r = d.req(Method::POST, "/api/v1/auth/oidc/device").json(&json!({"token_name": "cli"})).send().await.unwrap();
    let dev: Value = r.json().await.unwrap();
    assert_eq!(dev["user_code"], "ABCD-EFGH");
    let poll = || d.req(Method::POST, "/api/v1/auth/oidc/device/poll").json(&json!({"handle": dev["handle"]})).send();
    assert_eq!(poll().await.unwrap().status(), StatusCode::ACCEPTED);
    let r = poll().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let cli: Value = r.json().await.unwrap();
    assert_eq!((cli["principal"].as_str(), cli["role"].as_str()), (Some("oidc:alice"), Some("operator")));
    let cli = cli["token"].as_str().unwrap().to_string();
    assert_eq!(
        d.req(Method::POST, "/api/v1/maintenance/gc").bearer_auth(&cli).send().await.unwrap().status(),
        StatusCode::ACCEPTED
    );

    // Logout returns the provider's end-session URL.
    let r = d
        .req(Method::POST, "/api/v1/auth/logout")
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", &csrf)
        .send()
        .await
        .unwrap();
    let v: Value = r.json().await.unwrap();
    assert!(v["logout_url"].as_str().unwrap().starts_with(&format!("{}/logout?", idp.url)));

    // The user loses the group: login refused, tokens revoked.
    idp.set_user("alice", json!(["/other"]));
    assert_eq!(oidc_browser_login(&d, "/").await.unwrap_err(), StatusCode::FORBIDDEN);
    for t in [&personal, &cli] {
        let r = d.req(Method::GET, "/api/v1/status").bearer_auth(t).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let audit: Vec<String> =
        d.state.runner.context().db.audit_entries(50).await.unwrap().into_iter().map(|a| a.action).collect();
    assert!(audit.contains(&"auth.login.denied".to_string()) && audit.contains(&"auth.login".to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identity_provider_down_root_still_works() {
    let d = start(
        r#"
        public_url = "https://rr.test"
        [oidc]
        issuer = "http://127.0.0.1:9"
        client_id = "rustyrepo"
        roles = { admin = ["a"] }
        [ldap]
        kind = "openldap"
        urls = ["ldap://127.0.0.1:9"]
        user_base = "dc=x"
        timeout = "2s"
        roles = { admin = ["a"] }
        "#,
    )
    .await;
    let r = d.req(Method::GET, "/api/v1/auth/oidc/login").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(d.login("alice", "pw").await.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(d.login("root", "correct horse battery").await.status(), StatusCode::OK);
}
