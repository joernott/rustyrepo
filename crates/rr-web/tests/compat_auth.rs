//! Login through the API against real identity sources: OpenLDAP and
//! Keycloak (started by `tests/compat/auth.sh`; ignored by default).

use std::sync::Arc;

use reqwest::{Method, StatusCode, header};
use rr_core::config::Config;
use rr_core::logging::JobLogs;
use rr_core::secrets::MasterKey;
use rr_jobs::JobRunner;
use rr_web::{AppState, Listener};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run tests/compat/auth.sh"))
}

struct Daemon {
    _dir: tempfile::TempDir,
    admin: String,
    stop: CancellationToken,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[allow(deprecated)] // ring provider, see rr_fetch::http::init_crypto
fn client() -> reqwest::Client {
    static C: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
    })
    .clone()
}

/// A browser: keeps cookies, does not follow redirects.
fn browser() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).cookie_store(true).build().unwrap()
}

async fn start(auth_toml: &str) -> Daemon {
    let dir = tempfile::tempdir().unwrap();
    let mut config =
        Config { data_dir: dir.path().join("data"), master_key: dir.path().join("master.key"), ..Default::default() };
    config.content.listen = "127.0.0.1:0".parse().unwrap();
    config.admin.listen = "127.0.0.1:0".parse().unwrap();
    let auth_toml = auth_toml.replace("$DIR", &dir.path().display().to_string());
    std::fs::write(dir.path().join("ldap.pw"), "admin-secret\n").unwrap();
    std::fs::write(dir.path().join("oidc.secret"), "rustyrepo-test-secret\n").unwrap();
    config.auth = toml::from_str(&auth_toml).unwrap();
    config.auth.validate().unwrap();
    MasterKey::load_or_create(&config.master_key).unwrap();
    let ctx = Arc::new(rr_sync::Context::open(config).await.unwrap());
    let logs = JobLogs::new(&ctx.paths.job_logs);
    let runner = JobRunner::new(ctx.clone(), logs);
    let state = AppState::new(runner.clone()).await.unwrap();
    let stop = CancellationToken::new();
    let a = Listener::bind("admin", &ctx.config.admin).await.unwrap();
    let admin = format!("http://{}", a.local_addr());
    tokio::spawn(a.serve(rr_web::admin_router(state), stop.clone()));
    Daemon { _dir: dir, admin, stop }
}

fn set_cookie(r: &reqwest::Response, name: &str) -> Option<String> {
    r.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with(&format!("{name}=")))
        .map(|v| v.split(';').next().unwrap().to_string())
}

async fn ldap_modify(dn: &str, group: &str, add: bool) {
    let url = format!("ldap://127.0.0.1:{}", env("RR_TEST_OPENLDAP_PORT"));
    let (conn, mut l) = ldap3::LdapConnAsync::new(&url).await.unwrap();
    ldap3::drive!(conn);
    l.simple_bind("cn=admin,dc=example,dc=org", "admin-secret").await.unwrap().success().unwrap();
    let values = std::collections::HashSet::from([dn]);
    let m = if add { ldap3::Mod::Add("member", values) } else { ldap3::Mod::Delete("member", values) };
    l.modify(group, vec![m]).await.unwrap().success().unwrap();
    l.unbind().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs tests/compat/auth.sh"]
async fn ldap_login_and_token_revalidation() {
    let d = start(&format!(
        r#"
        [ldap]
        kind = "openldap"
        urls = ["ldap://127.0.0.1:{}"]
        starttls = true
        ca_file = "{}"
        bind_dn = "cn=admin,dc=example,dc=org"
        bind_password_file = "$DIR/ldap.pw"
        user_base = "ou=people,dc=example,dc=org"
        cache = "1s"
        roles = {{ admin = ["rr-admins"], operator = ["rr-operators"], viewer = ["staff"] }}
        "#,
        env("RR_TEST_OPENLDAP_PORT"),
        env("RR_TEST_OPENLDAP_CA")
    ))
    .await;
    let c = client();
    let login = |user: &str, pw: &str, token: bool| {
        let mut b = json!({"username": user, "password": pw});
        if token {
            b["token"] = json!({"name": "cli", "expires_in": "1h"});
        }
        c.post(format!("{}/api/v1/auth/login", d.admin)).json(&b).send()
    };
    // Browser session for alice (admin).
    let r = login("alice", "alice-pw", false).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let cookie = set_cookie(&r, "rr_session").unwrap();
    let me: Value = c
        .get(format!("{}/api/v1/auth/me", d.admin))
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((me["principal"].as_str(), me["role"].as_str()), (Some("ldap:alice"), Some("admin")));
    assert_eq!(login("alice", "wrong", false).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(login("mallory", "mallory-pw", false).await.unwrap().status(), StatusCode::FORBIDDEN);

    // CLI login of dan (operator) gives a personal token.
    let v: Value = login("dan", "dan-pw", true).await.unwrap().json().await.unwrap();
    assert_eq!(v["role"], "operator");
    let token = v["token"].as_str().unwrap().to_string();
    let gc = || c.request(Method::POST, format!("{}/api/v1/maintenance/gc", d.admin)).bearer_auth(&token).send();
    let status = || c.get(format!("{}/api/v1/status", d.admin)).bearer_auth(&token).send();
    assert_eq!(gc().await.unwrap().status(), StatusCode::ACCEPTED);

    // Removed from rr-operators: the token keeps only viewer rights.
    let dan = "uid=dan,ou=people,dc=example,dc=org";
    ldap_modify(dan, "cn=rr-operators,ou=groups,dc=example,dc=org", false).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(gc().await.unwrap().status(), StatusCode::FORBIDDEN);
    assert_eq!(status().await.unwrap().status(), StatusCode::OK);
    // Removed from staff too: the token stops working.
    ldap_modify(dan, "cn=staff,ou=groups,dc=example,dc=org", false).await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(status().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    ldap_modify(dan, "cn=staff,ou=groups,dc=example,dc=org", true).await;
    ldap_modify(dan, "cn=rr-operators,ou=groups,dc=example,dc=org", true).await;
}

fn oidc_config() -> String {
    format!(
        r#"
        public_url = "https://rr.test"
        [oidc]
        issuer = "{}/realms/rustyrepo"
        client_id = "rustyrepo"
        client_secret_file = "$DIR/oidc.secret"
        roles = {{ admin = ["/rr-admins"], operator = ["rr-operators"] }}
        "#,
        env("RR_TEST_KEYCLOAK")
    )
}

/// GET, following redirects inside Keycloak (not to rustyrepo).
async fn get_follow(b: &reqwest::Client, url: &str) -> reqwest::Response {
    let mut url = reqwest::Url::parse(url).unwrap();
    for _ in 0..10 {
        let r = b.get(url.clone()).send().await.unwrap();
        if !r.status().is_redirection() {
            return r;
        }
        let next = url.join(r.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        if next.host_str() == Some("rr.test") {
            return r;
        }
        url = next;
    }
    panic!("too many redirects");
}

/// The `action` of the first form in a page.
fn form_action(html: &str, marker: &str) -> String {
    let form = &html[html.find(marker).unwrap_or_else(|| panic!("no {marker} in {html}"))..];
    form.split("action=\"").nth(1).unwrap().split('"').next().unwrap().replace("&amp;", "&")
}

/// Fills in Keycloak's login form; returns the response to the POST.
async fn keycloak_login(b: &reqwest::Client, url: &str, user: &str) -> reqwest::Response {
    let page = get_follow(b, url).await;
    assert_eq!(page.status(), StatusCode::OK, "{url}");
    let html = page.text().await.unwrap();
    b.post(form_action(&html, "kc-form-login"))
        .form(&[("username", user), ("password", &format!("{user}-pw")), ("credentialId", "")])
        .send()
        .await
        .unwrap()
}

/// Browser login through rustyrepo and Keycloak; the session cookie.
async fn oidc_login(d: &Daemon, user: &str) -> Result<String, StatusCode> {
    let r = client().get(format!("{}/api/v1/auth/oidc/login", d.admin)).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::FOUND);
    let binding = set_cookie(&r, "rr_oidc").unwrap();
    let idp = r.headers()[header::LOCATION].to_str().unwrap().to_string();
    let r = keycloak_login(&browser(), &idp, user).await;
    assert_eq!(r.status(), StatusCode::FOUND, "{}", r.text().await.unwrap_or_default());
    let back = r.headers()[header::LOCATION].to_str().unwrap().to_string();
    let path = back.strip_prefix("https://rr.test").expect("redirect URI");
    let r = client().get(format!("{}{path}", d.admin)).header(header::COOKIE, binding).send().await.unwrap();
    if r.status() != StatusCode::FOUND {
        return Err(r.status());
    }
    Ok(set_cookie(&r, "rr_session").unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs tests/compat/auth.sh"]
async fn keycloak_browser_and_device_login() {
    let d = start(&oidc_config()).await;
    let c = client();
    let cookie = oidc_login(&d, "kc-alice").await.unwrap();
    let me: Value = c
        .get(format!("{}/api/v1/auth/me", d.admin))
        .header(header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!((me["principal"].as_str(), me["role"].as_str()), (Some("oidc:kc-alice"), Some("admin")));
    let bob = oidc_login(&d, "kc-bob").await.unwrap();
    let me: Value = c
        .get(format!("{}/api/v1/auth/me", d.admin))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["role"], "operator");
    // No group: refused.
    assert_eq!(oidc_login(&d, "kc-carol").await.unwrap_err(), StatusCode::FORBIDDEN);

    // Logout: Keycloak's end-session URL.
    let r = c
        .post(format!("{}/api/v1/auth/logout", d.admin))
        .header(header::COOKIE, &cookie)
        .header("X-CSRF-Token", me_csrf(&d, &cookie).await)
        .send()
        .await
        .unwrap();
    let v: Value = r.json().await.unwrap();
    assert!(v["logout_url"].as_str().unwrap().contains("/realms/rustyrepo/protocol/openid-connect/logout"));

    // Device login (CLI): the user confirms in a browser.
    let dev: Value = c
        .post(format!("{}/api/v1/auth/oidc/device", d.admin))
        .json(&json!({"token_name": "cli"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let poll =
        || c.post(format!("{}/api/v1/auth/oidc/device/poll", d.admin)).json(&json!({"handle": dev["handle"]})).send();
    assert_eq!(poll().await.unwrap().status(), StatusCode::ACCEPTED);
    let b = browser();
    let r = keycloak_login(&b, dev["verification_uri_complete"].as_str().unwrap(), "kc-bob").await;
    // Keycloak asks for consent to the device grant.
    let mut r = r;
    for _ in 0..3 {
        if r.status().is_redirection() {
            let base = r.url().clone();
            r = get_follow(&b, base.join(r.headers()[header::LOCATION].to_str().unwrap()).unwrap().as_str()).await;
            continue;
        }
        let page_url = r.url().clone();
        let html = r.text().await.unwrap();
        if !html.contains("name=\"accept\"") {
            break;
        }
        let code = html.split("name=\"code\" value=\"").nth(1).map(|s| s.split('"').next().unwrap().to_string());
        let mut form = vec![("accept", "Yes".to_string())];
        if let Some(code) = code {
            form.push(("code", code));
        }
        r = b.post(page_url.join(&form_action(&html, "<form")).unwrap()).form(&form).send().await.unwrap();
    }
    let mut token = None;
    for _ in 0..20 {
        let r = poll().await.unwrap();
        if r.status() == StatusCode::OK {
            token = Some(r.json::<Value>().await.unwrap()["token"].as_str().unwrap().to_string());
            break;
        }
        assert_eq!(r.status(), StatusCode::ACCEPTED);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    let token = token.expect("device login finished");
    let me: Value =
        c.get(format!("{}/api/v1/auth/me", d.admin)).bearer_auth(&token).send().await.unwrap().json().await.unwrap();
    assert_eq!((me["principal"].as_str(), me["role"].as_str()), (Some("oidc:kc-bob"), Some("operator")));
}

async fn me_csrf(d: &Daemon, cookie: &str) -> String {
    let me: Value = client()
        .get(format!("{}/api/v1/auth/me", d.admin))
        .header(header::COOKIE, cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    me["csrf"].as_str().unwrap().to_string()
}
