//! OIDC relying party against a mock identity provider.

use std::collections::HashMap;
use std::sync::Arc;

use rr_auth::Role;
use rr_auth::jwt::testing::Signer;
use rr_auth::oidc::{DevicePoll, Oidc, OidcError};
use rr_core::auth_config::OidcConfig;
use rr_testkit::oidc::MockIdp;
use serde_json::json;

const RSA: &[u8] = include_bytes!("fixtures/rsa-test-key.pk8");

fn signer_fns(s: Signer) -> (rr_testkit::oidc::SignFn, serde_json::Value) {
    let jwks = json!({"keys": [s.jwk()]});
    let s = Arc::new(s);
    (Box::new(move |c| s.sign(c)), jwks)
}

async fn start_idp() -> MockIdp {
    let (sign, jwks) = signer_fns(Signer::rsa("k1", RSA));
    let idp = MockIdp::start("rustyrepo", Some("s3cret"), sign, jwks).await;
    idp.set_user("alice", json!(["/staff", "/rr-operators"]));
    idp
}

fn config(issuer: &str, dir: &std::path::Path) -> OidcConfig {
    let secret = dir.join("secret");
    std::fs::write(&secret, "s3cret\n").unwrap();
    toml::from_str(&format!(
        r#"
        issuer = "{issuer}"
        client_id = "rustyrepo"
        client_secret_file = "{}"
        roles = {{ admin = ["rr-admins"], operator = ["rr-operators"], viewer = ["staff"] }}
        "#,
        secret.display()
    ))
    .unwrap()
}

/// Plays the browser: follows the authorization URL to the redirect and
/// returns (code, state).
async fn browser(url: &str) -> (String, String) {
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let r = c.get(url).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::FOUND);
    let loc = reqwest::Url::parse(r.headers()[reqwest::header::LOCATION].to_str().unwrap()).unwrap();
    assert!(loc.as_str().starts_with("https://rr.example.com/api/v1/auth/oidc/callback?"));
    let q: HashMap<String, String> = loc.query_pairs().into_owned().collect();
    (q["code"].clone(), q["state"].clone())
}

#[tokio::test]
async fn authorization_code_flow() {
    let idp = start_idp().await;
    let dir = tempfile::tempdir().unwrap();
    let oidc = Oidc::new(&config(&idp.url, dir.path()), "https://rr.example.com/", "test").unwrap();
    oidc.ready().await.unwrap();

    let req = oidc.authorize().await.unwrap();
    let (code, state) = browser(&req.url).await;
    assert_eq!(state, req.state);
    let user = oidc.exchange(&code, &req.verifier, &req.nonce).await.unwrap();
    assert_eq!(
        (user.username.as_str(), user.subject.as_str(), user.role),
        ("alice", "sub-alice", Some(Role::Operator))
    );

    // A code works once; a wrong PKCE verifier is refused.
    assert!(matches!(oidc.exchange(&code, &req.verifier, &req.nonce).await, Err(OidcError::Rejected(_))));
    let req = oidc.authorize().await.unwrap();
    let (code, _) = browser(&req.url).await;
    assert!(matches!(oidc.exchange(&code, "wrong-verifier", &req.nonce).await, Err(OidcError::Rejected(_))));
    // Nonce mismatch.
    let req = oidc.authorize().await.unwrap();
    let (code, _) = browser(&req.url).await;
    assert!(matches!(oidc.exchange(&code, &req.verifier, "other-nonce").await, Err(OidcError::Rejected(_))));

    // No matching group: logged in, but without a role.
    idp.set_user("alice", json!(["/nobody"]));
    let req = oidc.authorize().await.unwrap();
    let (code, _) = browser(&req.url).await;
    assert_eq!(oidc.exchange(&code, &req.verifier, &req.nonce).await.unwrap().role, None);

    // Groups only from userinfo.
    idp.set_user("alice", json!(["/rr-admins"]));
    idp.state.lock().unwrap().groups_in_userinfo = true;
    let req = oidc.authorize().await.unwrap();
    let (code, _) = browser(&req.url).await;
    assert_eq!(oidc.exchange(&code, &req.verifier, &req.nonce).await.unwrap().role, Some(Role::Admin));

    let out = oidc.logout_url(Some("tok"), "https://rr.example.com/").await.unwrap();
    assert!(out.starts_with(&format!("{}/logout?", idp.url)) && out.contains("id_token_hint=tok"));
}

#[tokio::test]
async fn key_rotation_and_forged_tokens() {
    let idp = start_idp().await;
    let dir = tempfile::tempdir().unwrap();
    let oidc = Oidc::new(&config(&idp.url, dir.path()), "https://rr.example.com", "test").unwrap();
    oidc.ready().await.unwrap();

    // The provider rotates to a new key after we cached the old set.
    {
        let (sign, jwks) = signer_fns(Signer::es256("k2"));
        let mut i = idp.state.lock().unwrap();
        i.sign = sign;
        i.jwks = jwks;
    }
    let req = oidc.authorize().await.unwrap();
    let (code, _) = browser(&req.url).await;
    assert_eq!(oidc.exchange(&code, &req.verifier, &req.nonce).await.unwrap().username, "alice");

    // A token signed by a key the provider does not publish.
    let claims = json!({"iss": idp.url, "aud": "rustyrepo", "sub": "x", "exp": rr_core::time::now() + 60});
    let forged = Signer::es256("k2").sign(&claims);
    assert!(matches!(oidc.validate(&forged, None).await, Err(OidcError::Rejected(_))));
}

#[tokio::test]
async fn device_flow() {
    let idp = start_idp().await;
    idp.state.lock().unwrap().device_pending_polls = 2;
    let dir = tempfile::tempdir().unwrap();
    let oidc = Oidc::new(&config(&idp.url, dir.path()), "https://rr.example.com", "test").unwrap();
    let d = oidc.device_start().await.unwrap();
    assert_eq!((d.user_code.as_str(), d.interval), ("ABCD-EFGH", 1));
    assert!(matches!(oidc.device_poll(&d.device_code, &d.verifier).await.unwrap(), DevicePoll::Pending));
    assert!(matches!(oidc.device_poll(&d.device_code, &d.verifier).await.unwrap(), DevicePoll::Pending));
    let DevicePoll::Done(u) = oidc.device_poll(&d.device_code, &d.verifier).await.unwrap() else { panic!() };
    assert_eq!(u.role, Some(Role::Operator));
}

#[tokio::test]
async fn wrong_client_secret_and_unreachable_provider() {
    let idp = start_idp().await;
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(&idp.url, dir.path());
    std::fs::write(cfg.client_secret_file.as_ref().unwrap(), "wrong").unwrap();
    let oidc = Oidc::new(&cfg, "https://rr.example.com", "test").unwrap();
    let req = oidc.authorize().await.unwrap();
    let (code, _) = browser(&req.url).await;
    assert!(oidc.exchange(&code, &req.verifier, &req.nonce).await.is_err());

    cfg.issuer = "http://127.0.0.1:9".into();
    let oidc = Oidc::new(&cfg, "https://rr.example.com", "test").unwrap();
    assert!(matches!(oidc.ready().await, Err(OidcError::Unavailable(_))));
    assert!(matches!(oidc.authorize().await, Err(OidcError::Unavailable(_))));
}
