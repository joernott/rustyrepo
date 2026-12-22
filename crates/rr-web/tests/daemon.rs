use rr_store::BlobStore as _;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use rr_core::config::Config;
use rr_core::logging::JobLogs;
use rr_core::secrets::MasterKey;
use rr_jobs::JobRunner;
use rr_testkit::fixture;
use rr_testkit::http::TestServer;
use rr_web::{AppState, Listener};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Daemon {
    _dir: tempfile::TempDir,
    content: String,
    admin: String,
    token: String,
    state: AppState,
    stop: CancellationToken,
    _upstream: TestServer,
}

fn client() -> reqwest::Client {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

async fn start() -> Daemon {
    let upstream = TestServer::start(fixture("rpm/v1")).await;
    let dir = tempfile::tempdir().unwrap();
    let mut config =
        Config { data_dir: dir.path().join("data"), master_key: dir.path().join("master.key"), ..Default::default() };
    config.content.listen = "127.0.0.1:0".parse().unwrap();
    config.content.directory_listing = true;
    config.admin.listen = "127.0.0.1:0".parse().unwrap();
    MasterKey::load_or_create(&config.master_key).unwrap();
    let ctx = Arc::new(rr_sync::Context::open(config).await.unwrap());
    let logs = JobLogs::new(&ctx.paths.job_logs);
    let _ = rr_core::logging::init(
        rr_core::config::LogFormat::Text,
        "info",
        &rr_core::logging::LogTarget::Stderr,
        Some(&logs),
    );
    let toml = format!(
        r#"
[[remote]]
name = "up"
type = "rpm"
url = "{}"

[[repository]]
name = "el9"
remotes = ["up"]
publications = [
  {{ path = "el9/os", follow = "latest" }},
  {{ path = "private/el9", follow = "latest", access = {{ users = ["alice"] }} }},
  {{ path = "lan/el9", follow = "latest", access = {{ allow = ["10.0.0.0/8"] }} }},
  {{ path = "el9/prod" }},
]

[[repository]]
name = "local"
type = "rpm"
strategy = "rebuild"
sources = ["upload"]
signing_key = "ours"
publications = [{{ path = "local", follow = "latest" }}]
"#,
        upstream.url()
    );
    rr_sync::keys::generate(&ctx, "ours", "T <t@example.invalid>", rr_pgp::KeyAlgo::Ed25519).await.unwrap();
    rr_sync::apply::apply(&ctx, &rr_core::model::ApplyFile::parse(&toml).unwrap(), false).await.unwrap();
    let (token, hash) = rr_web::auth::new_token();
    ctx.db
        .create_api_token(&rr_db::NewApiToken {
            name: "ci",
            token_hash: &hash,
            kind: "service",
            owner: "",
            role: "admin",
            repositories: None,
            expires_at: None,
            created_by: "test",
        })
        .await
        .unwrap();
    ctx.db.set_content_user("alice", &rr_web::auth::hash_password("s3cret")).await.unwrap();
    let runner = JobRunner::new(ctx.clone(), logs);
    let state = AppState::new(runner.clone()).await.unwrap();
    let stop = CancellationToken::new();
    let c = Listener::bind("content", &ctx.config().content).await.unwrap();
    let a = Listener::bind("admin", &ctx.config().admin).await.unwrap();
    let (content, admin) = (format!("http://{}", c.local_addr()), format!("http://{}", a.local_addr()));
    tokio::spawn(c.serve(rr_web::content_router(state.clone()), stop.clone()));
    tokio::spawn(a.serve(rr_web::admin_router(state.clone()), stop.clone()));
    tokio::spawn({
        let r = runner.clone();
        async move { r.run().await }
    });
    Daemon { _dir: dir, content, admin, token, state, stop, _upstream: upstream }
}

impl Daemon {
    fn api(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        client().request(method, format!("{}{path}", self.admin)).bearer_auth(&self.token)
    }

    async fn wait_job(&self, id: i64) -> Value {
        for _ in 0..400 {
            let j: Value = self
                .api(reqwest::Method::GET, &format!("/api/v1/jobs/{id}"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if !matches!(j["state"].as_str(), Some("queued" | "running")) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("job {id} did not finish");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn api_and_content() {
    let d = start().await;
    let c = client();
    use reqwest::Method as M;

    // Unauthenticated: health yes, API no.
    assert_eq!(c.get(format!("{}/healthz", d.admin)).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(c.get(format!("{}/readyz", d.admin)).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(c.get(format!("{}/api/v1/status", d.admin)).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let r = c.get(format!("{}/api/v1/status", d.admin)).bearer_auth("rr_wrong").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let st: Value = d.api(M::GET, "/api/v1/status").send().await.unwrap().json().await.unwrap();
    assert_eq!(st["repositories"], 2);

    // Sync via the API, follow the log via SSE.
    let r = d.api(M::POST, "/api/v1/repositories/el9/sync").json(&json!({"force": false})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let job = r.json::<Value>().await.unwrap()["job"].as_i64().unwrap();
    let listed: Value = d.api(M::GET, "/api/v1/jobs?repository=el9").send().await.unwrap().json().await.unwrap();
    assert_eq!(listed[0]["id"], job);
    assert_eq!(listed[0]["repository"], "el9");
    let sse = d.api(M::GET, &format!("/api/v1/jobs/{job}/events")).send().await.unwrap();
    assert_eq!(sse.headers()["content-type"], "text/event-stream");
    let text = tokio::time::timeout(Duration::from_secs(20), sse.text()).await.unwrap().unwrap();
    assert!(text.contains("event: log") && text.contains("snapshot"), "{text}");
    assert!(text.contains("event: end") && text.contains("\"succeeded\""), "{text}");
    let j = d.wait_job(job).await;
    assert_eq!(j["stats"]["packages"], 5);
    let log = d.api(M::GET, &format!("/api/v1/jobs/{job}/log")).send().await.unwrap();
    let next: u64 = log.headers()["x-log-offset"].to_str().unwrap().parse().unwrap();
    assert!(next > 0 && log.text().await.unwrap().contains("published"));
    assert_eq!(
        d.api(M::GET, &format!("/api/v1/jobs/{job}/log?offset={next}")).send().await.unwrap().text().await.unwrap(),
        ""
    );
    assert_eq!(d.api(M::GET, "/api/v1/jobs/999").send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(
        d.api(M::POST, &format!("/api/v1/jobs/{job}/cancel")).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );

    // Content: GET, HEAD, ETag/304, Range, listing, redirects.
    let url = format!("{}/el9/os/repodata/repomd.xml", d.content);
    let full = c.get(&url).send().await.unwrap();
    assert_eq!(full.status(), StatusCode::OK);
    assert_eq!(full.headers()["cache-control"], "no-cache");
    let etag = full.headers()["etag"].to_str().unwrap().to_string();
    let body = full.bytes().await.unwrap();
    assert_eq!(&body[..], &std::fs::read(fixture("rpm/v1/repodata/repomd.xml")).unwrap()[..]);
    let head = c.head(&url).send().await.unwrap();
    assert_eq!(head.headers()["content-length"], body.len().to_string().as_str());
    assert_eq!(c.get(&url).header("If-None-Match", &etag).send().await.unwrap().status(), StatusCode::NOT_MODIFIED);
    let part = c.get(&url).header("Range", "bytes=10-19").send().await.unwrap();
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.headers()["content-range"], format!("bytes 10-19/{}", body.len()).as_str());
    assert_eq!(&part.bytes().await.unwrap()[..], &body[10..20]);
    let stale = c.get(&url).header("Range", "bytes=0-9").header("If-Range", "\"old\"").send().await.unwrap();
    assert_eq!(stale.status(), StatusCode::OK);
    assert_eq!(
        c.get(&url).header("Range", "bytes=99999-").send().await.unwrap().status(),
        StatusCode::RANGE_NOT_SATISFIABLE
    );
    let pkg = c.get(format!("{}/el9/os/Packages/hello-1.0-1.noarch.rpm", d.content)).send().await.unwrap();
    assert_eq!(pkg.headers()["content-type"], "application/x-rpm");
    assert_eq!(pkg.headers()["cache-control"], "public, max-age=3600");
    let dir = c.get(format!("{}/el9/os", d.content)).send().await.unwrap();
    assert_eq!(dir.status(), StatusCode::MOVED_PERMANENTLY);
    let listing = c.get(format!("{}/el9/os/", d.content)).send().await.unwrap().text().await.unwrap();
    assert!(listing.contains("href=\"repodata/\"") && listing.contains("Packages/"), "{listing}");
    for bad in ["/el9/os/../../master.key", "/el9/%2e%2e/%2e%2e/rustyrepo.db", "/el9/os/.hidden", "/nope"] {
        assert_eq!(c.get(format!("{}{bad}", d.content)).send().await.unwrap().status(), StatusCode::NOT_FOUND, "{bad}");
    }
    assert_eq!(c.post(&url).send().await.unwrap().status(), StatusCode::METHOD_NOT_ALLOWED);

    // A link in public/ to anything outside the publications and trees
    // (database, pool, staging) is not served.
    let data = d._dir.path().join("data");
    std::os::unix::fs::symlink(data.join("rustyrepo.db"), data.join("public/leak.db")).unwrap();
    assert!(data.join("public/leak.db").exists());
    assert_eq!(c.get(format!("{}/leak.db", d.content)).send().await.unwrap().status(), StatusCode::NOT_FOUND);

    // Access rules.
    let p = format!("{}/private/el9/repodata/repomd.xml", d.content);
    assert_eq!(c.get(&p).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(c.get(&p).basic_auth("alice", Some("wrong")).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(c.get(&p).basic_auth("alice", Some("s3cret")).send().await.unwrap().status(), StatusCode::OK);
    // Guessing is rate limited per address: the 10th failure locks it for 1 s.
    for _ in 0..10 {
        let st = c.get(&p).basic_auth("alice", Some("guess")).send().await.unwrap().status();
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }
    let r = c.get(&p).basic_auth("alice", Some("s3cret")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers().contains_key("retry-after"));
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(c.get(&p).basic_auth("alice", Some("s3cret")).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        c.get(format!("{}/lan/el9/repodata/repomd.xml", d.content)).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // Promotion: pinned publication gets the snapshot of el9/os.
    let r = d.api(M::PUT, "/api/v1/publications/el9/prod").json(&json!({"source": "el9/os"})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{:?}", r.text().await);
    assert_eq!(
        c.get(format!("{}/el9/prod/repodata/repomd.xml", d.content)).send().await.unwrap().status(),
        StatusCode::OK
    );
    let pubs: Value = d.api(M::GET, "/api/v1/publications").send().await.unwrap().json().await.unwrap();
    assert_eq!(pubs.as_array().unwrap().len(), 5);

    // Upload via multipart, then remove.
    let form = reqwest::multipart::Form::new()
        .part(
            "file",
            reqwest::multipart::Part::bytes(std::fs::read(fixture("rpm/v1/Packages/hello-1.0-1.noarch.rpm")).unwrap())
                .file_name("hello-1.0-1.noarch.rpm"),
        )
        .part(
            "file",
            reqwest::multipart::Part::bytes(std::fs::read(fixture("rpm/v1/Packages/world-2.0-1.noarch.rpm")).unwrap())
                .file_name("world-2.0-1.noarch.rpm"),
        );
    let r = d.api(M::POST, "/api/v1/repositories/local/uploads").multipart(form).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::ACCEPTED);
    let j = d.wait_job(r.json::<Value>().await.unwrap()["job"].as_i64().unwrap()).await;
    assert_eq!(j["state"], "succeeded", "{j}");
    assert_eq!(j["stats"]["added"].as_array().unwrap().len(), 2);
    let ups: Value = d.api(M::GET, "/api/v1/repositories/local/uploads").send().await.unwrap().json().await.unwrap();
    assert_eq!(ups.as_array().unwrap().len(), 2);
    assert_eq!(
        c.get(format!("{}/local/repodata/repomd.xml.asc", d.content)).send().await.unwrap().status(),
        StatusCode::OK
    );
    let bad = reqwest::multipart::Form::new()
        .part("file", reqwest::multipart::Part::bytes(vec![1, 2]).file_name("../evil.sh"));
    assert_eq!(
        d.api(M::POST, "/api/v1/repositories/local/uploads").multipart(bad).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let r = d
        .api(M::POST, "/api/v1/repositories/local/uploads/remove")
        .json(&json!({"patterns": ["world"]}))
        .send()
        .await
        .unwrap();
    let j = d.wait_job(r.json::<Value>().await.unwrap()["job"].as_i64().unwrap()).await;
    assert_eq!(j["stats"]["removed"].as_array().unwrap().len(), 1);

    // Apply and export.
    let r = d
        .api(M::POST, "/api/v1/apply?dry_run=true")
        .header("content-type", "application/toml")
        .body("[[remote]]\nname = \"x\"\ntype = \"rpm\"\nurl = \"http://example.invalid/\"\n")
        .send()
        .await
        .unwrap();
    let rep: Value = r.json().await.unwrap();
    assert_eq!(rep["changes"][0]["action"], "create");
    let r = d
        .api(M::POST, "/api/v1/apply")
        .header("content-type", "application/toml")
        .body("not toml [")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let exported = d.api(M::GET, "/api/v1/export?format=toml").send().await.unwrap().text().await.unwrap();
    assert!(exported.contains("name = \"el9\"") && !exported.contains("name = \"x\""));
    // YAML is the default, and what `apply` takes back unchanged.
    let r = d.api(M::GET, "/api/v1/export").send().await.unwrap();
    assert_eq!(r.headers()["content-type"], "application/yaml");
    let exported = r.text().await.unwrap();
    assert!(exported.contains("repositories:\n  el9:") && exported.contains("remotes:"), "{exported}");
    let r = d
        .api(M::POST, "/api/v1/apply?dry_run=true")
        .header("content-type", "application/yaml")
        .body(exported)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let rep: Value = r.json().await.unwrap();
    assert!(rep["changes"].as_array().unwrap().iter().all(|c| c["action"] == "unchanged"), "{rep}");
    // JSON takes the same shape (by name) as YAML.
    let r = d
        .api(M::POST, "/api/v1/apply?dry_run=true")
        .json(&json!({"remotes": {"byname": {"type": "rpm", "url": "https://example.invalid/x/"}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["changes"][0]["name"], "byname");
    // Key files are paths on the server: not through the API.
    let r = d
        .api(M::POST, "/api/v1/apply")
        .header("content-type", "application/yaml")
        .body("signing_keys:\n  k:\n    secret_key_file: /etc/shadow\n")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Keys, audit, gc, metrics, OpenAPI.
    let keys: Value = d.api(M::GET, "/api/v1/keys").send().await.unwrap().json().await.unwrap();
    assert_eq!(keys[0]["name"], "ours");
    assert!(keys[0].get("secret_key").is_none());
    let pk = d.api(M::GET, "/api/v1/keys/ours").send().await.unwrap().text().await.unwrap();
    assert!(pk.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
    // Importing an existing, passphrase-protected key.
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/keys");
    let secret = std::fs::read_to_string(fixture.join("subkey-protected.sec.asc")).unwrap();
    let import = |name: &'static str, pass: Option<&'static str>| {
        let mut body = json!({"name": name, "secret_key": secret});
        if let Some(p) = pass {
            body["passphrase"] = json!(p);
        }
        d.api(M::POST, "/api/v1/keys/import").json(&body).send()
    };
    let r = import("theirs", None).await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert!(r.text().await.unwrap().contains("passphrase"));
    assert_eq!(import("theirs", Some("wrong")).await.unwrap().status(), StatusCode::BAD_REQUEST);
    let r = import("theirs", Some("fixture-passphrase")).await.unwrap();
    assert_eq!(r.status(), StatusCode::CREATED);
    let k: Value = r.json().await.unwrap();
    assert_eq!(k["fingerprint"].as_str().unwrap().to_uppercase(), "A594F6943F7D154D0F27FAB6AB77302D93D7F683");
    assert!(k.get("secret_key").is_none());
    assert_eq!(import("theirs", Some("fixture-passphrase")).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(d.api(M::DELETE, "/api/v1/keys/theirs").send().await.unwrap().status(), StatusCode::NO_CONTENT);
    let audit: Value = d.api(M::GET, "/api/v1/audit").send().await.unwrap().json().await.unwrap();
    assert!(audit.as_array().unwrap().iter().any(|a| a["action"] == "publish" && a["actor"] == "token:ci"));
    let r = d.api(M::POST, "/api/v1/maintenance/gc").send().await.unwrap();
    let j = d.wait_job(r.json::<Value>().await.unwrap()["job"].as_i64().unwrap()).await;
    assert_eq!(j["state"], "succeeded");
    let m = c.get(format!("{}/metrics", d.admin)).send().await.unwrap().text().await.unwrap();
    assert!(m.contains("rustyrepo_jobs{state=\"succeeded\"}"), "{m}");
    assert!(m.contains("rustyrepo_repository_last_success_timestamp_seconds{repository=\"el9\"}"));
    assert!(m.contains("rustyrepo_content_requests_total{code=\"2xx\"}"));
    let doc: Value = d.api(M::GET, "/api/v1/openapi.json").send().await.unwrap().json().await.unwrap();
    assert_eq!(doc["openapi"], "3.1.0");

    // Deleting a repository unpublishes it.
    assert_eq!(d.api(M::DELETE, "/api/v1/repositories/local").send().await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(
        c.get(format!("{}/local/repodata/repomd.xml", d.content)).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let _ = &d.state;
    d.stop.cancel();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ui_and_operator_views() {
    let d = start().await;
    let c = client();
    use reqwest::Method as M;

    // The UI: static files with a strict CSP, redirect from /.
    let r = c.get(format!("{}/", d.admin)).send().await.unwrap();
    assert!(r.status().is_redirection());
    assert_eq!(r.headers()["location"], "/ui/");
    let r = c.get(format!("{}/ui/", d.admin)).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "text/html; charset=utf-8");
    let csp = r.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(csp.contains("script-src 'self'") && csp.contains("frame-ancestors 'none'"), "{csp}");
    assert!(r.text().await.unwrap().contains("app.js"));
    let js = c.get(format!("{}/ui/app.js", d.admin)).send().await.unwrap();
    assert_eq!(js.headers()["content-type"], "text/javascript; charset=utf-8");
    assert!(!js.text().await.unwrap().contains("innerHTML"), "the UI must not use innerHTML");
    assert_eq!(c.get(format!("{}/ui/nope.js", d.admin)).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    // The colour schemes: a script that sets the scheme before the first
    // paint, and the font and textures (with their licences) from this server.
    assert!(csp.contains("font-src 'self'") && !csp.contains("unsafe"), "{csp}");
    let css = c.get(format!("{}/ui/app.css", d.admin)).send().await.unwrap().text().await.unwrap();
    for (path, ctype) in [
        ("theme.js", "text/javascript; charset=utf-8"),
        ("assets/din1451alt.ttf", "font/ttf"),
        ("assets/din1451alt_g.ttf", "font/ttf"),
        ("assets/rust-dark.webp", "image/webp"),
        ("assets/rust-plate.webp", "image/webp"),
        ("assets/OFL.txt", "text/plain; charset=utf-8"),
        ("assets/README.md", "text/plain; charset=utf-8"),
    ] {
        let r = c.get(format!("{}/ui/{path}", d.admin)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{path}");
        assert_eq!(r.headers()["content-type"], ctype, "{path}");
        assert!(!r.bytes().await.unwrap().is_empty(), "{path}");
        if path.ends_with(".ttf") || path.ends_with(".webp") {
            assert!(css.contains(path), "app.css does not use {path}");
        }
    }
    // Everything the style sheet loads is one of these files.
    for url in css.split("url(\"").skip(1).map(|s| s.split('"').next().unwrap()) {
        let r = c.get(format!("{}/ui/{url}", d.admin)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK, "{url}");
    }
    assert_eq!(c.get(format!("{}/ui/assets/nope.webp", d.admin)).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    let api = d.api(M::GET, "/api/v1/status").send().await.unwrap();
    assert_eq!(api.headers()["x-frame-options"], "DENY");
    assert_eq!(api.headers()["x-content-type-options"], "nosniff");
    // Root is offered to loopback clients only (default allow list).
    let p: Value = c.get(format!("{}/api/v1/auth/providers", d.admin)).send().await.unwrap().json().await.unwrap();
    assert_eq!(p["root"], true);

    // Connection test.
    let t: Value = d.api(M::POST, "/api/v1/remotes/up/test").send().await.unwrap().json().await.unwrap();
    assert_eq!(t["ok"], true, "{t}");
    assert!(t["report"]["details"][0].as_str().unwrap().contains("repomd.xml"), "{t}");
    assert_eq!(d.api(M::POST, "/api/v1/remotes/nope/test").send().await.unwrap().status(), StatusCode::NOT_FOUND);

    // Two syncs (v1, then v2 from another server) and their differences.
    let j = d.api(M::POST, "/api/v1/repositories/el9/sync").send().await.unwrap().json::<Value>().await.unwrap();
    d.wait_job(j["job"].as_i64().unwrap()).await;
    let v2 = TestServer::start(fixture("rpm/v2")).await;
    let r = d
        .api(M::POST, "/api/v1/apply")
        .json(&json!({"remote": [{"name": "up", "type": "rpm", "url": v2.url()}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{:?}", r.text().await);
    let j = d.api(M::POST, "/api/v1/repositories/el9/sync").send().await.unwrap().json::<Value>().await.unwrap();
    let j = d.wait_job(j["job"].as_i64().unwrap()).await;
    let snap = j["stats"]["snapshot_id"].as_i64().unwrap();
    let diff: Value =
        d.api(M::GET, &format!("/api/v1/snapshots/{snap}/diff")).send().await.unwrap().json().await.unwrap();
    assert!(diff["base"].is_i64(), "{diff}");
    let updated: Vec<&str> = diff["updated"].as_array().unwrap().iter().map(|u| u["name"].as_str().unwrap()).collect();
    assert_eq!(updated, ["hello", "secret-tool"], "{diff}");
    assert_eq!(diff["added"].as_array().unwrap().len(), 0);
    assert!(diff["other_changed"].as_u64().unwrap() > 0);
    let first: Value = d
        .api(M::GET, &format!("/api/v1/snapshots/{snap}/diff?base={snap}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["updated"].as_array().unwrap().len(), 0);

    // A failing remote: the test says why, the failed sync is a warning.
    let r = d
        .api(M::POST, "/api/v1/apply")
        .json(&json!({
            "remote": [{"name": "down", "type": "rpm", "url": "http://127.0.0.1:1/", "retries": 0}],
            "repository": [{"name": "broken", "remotes": ["down"]}],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{:?}", r.text().await);
    let t: Value = d.api(M::POST, "/api/v1/remotes/down/test").send().await.unwrap().json().await.unwrap();
    assert_eq!(t["ok"], false, "{t}");
    assert!(!t["error"].as_str().unwrap().is_empty());
    let j = d.api(M::POST, "/api/v1/repositories/broken/sync").send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(d.wait_job(j["job"].as_i64().unwrap()).await["state"], "failed");
    let st: Value = d.api(M::GET, "/api/v1/status").send().await.unwrap().json().await.unwrap();
    assert!(st["disk"]["total_bytes"].as_u64().unwrap() > 0, "{st}");
    let kinds: Vec<&str> = st["warnings"].as_array().unwrap().iter().map(|w| w["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["job_failed"], "{st}");

    // A damaged pool file: verification fails and the dashboard says so.
    let store = d.state.runner.context().store.clone();
    let blob = store.put_bytes(b"pool file", &rr_store::Expect::none()).await.unwrap();
    let path = rr_store::BlobStore::local_path(store.as_ref(), &blob.sha256).unwrap();
    let mut perm = std::fs::metadata(&path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(&path, perm).unwrap();
    std::fs::write(&path, b"damaged").unwrap();
    let j = d.api(M::POST, "/api/v1/maintenance/verify").send().await.unwrap().json::<Value>().await.unwrap();
    let j = d.wait_job(j["job"].as_i64().unwrap()).await;
    assert_eq!(j["state"], "failed", "{j}");
    assert_eq!(j["stats"]["corrupt"], json!([blob.sha256]), "{j}");
    let st: Value = d.api(M::GET, "/api/v1/status").send().await.unwrap().json().await.unwrap();
    let w = st["warnings"].as_array().unwrap().iter().find(|w| w["kind"] == "verify_failed").expect("verify warning");
    assert!(w["message"].as_str().unwrap().contains("1 corrupt and 0 missing"), "{w}");
    let u: Value = d.api(M::GET, "/api/v1/maintenance/usage").send().await.unwrap().json().await.unwrap();
    assert_eq!(u["unreferenced"]["blobs"], 1, "{u}");
    let j = d.api(M::POST, "/api/v1/maintenance/gc").json(&json!({"dry_run": true})).send().await.unwrap();
    let j = d.wait_job(j.json::<Value>().await.unwrap()["job"].as_i64().unwrap()).await;
    assert_eq!((j["state"].as_str(), j["params"]["dry_run"].as_bool()), (Some("succeeded"), Some(true)), "{j}");
    assert!(store.exists(&blob.sha256).await.unwrap());

    // A redacted secret without a stored one is refused.
    let r = d
        .api(M::POST, "/api/v1/apply")
        .json(&json!({"remote": [{"name": "s", "type": "rpm", "url": "http://x.invalid/",
            "auth": {"type": "basic", "username": "u", "password": "<redacted>"}}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Audit filter.
    let a: Value = d.api(M::GET, "/api/v1/audit?action=apply").send().await.unwrap().json().await.unwrap();
    assert!(!a.as_array().unwrap().is_empty() && a.as_array().unwrap().iter().all(|e| e["action"] == "apply"));
    d.stop.cancel();
}

/// A stand-in for GitHub, GitLab and a download page: answers by path and
/// records every request (method, path with query, body).
struct Forge {
    url: String,
    log: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
}

impl Forge {
    async fn start() -> Self {
        let log: Arc<std::sync::Mutex<Vec<(String, String, String)>>> = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (l, base) = (log.clone(), url.clone());
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let (l, base) = (l.clone(), base.clone());
            async move {
                use axum::response::IntoResponse;
                let method = req.method().to_string();
                let uri = req.uri().to_string();
                let auth = req.headers().get("authorization").map(|v| v.to_str().unwrap_or("").to_string());
                let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
                l.lock().unwrap().push((method.clone(), uri.clone(), String::from_utf8_lossy(&body).into_owned()));
                let path = uri.split('?').next().unwrap().to_string();
                let json = |v: Value| axum::Json(v).into_response();
                match (method.as_str(), path.as_str()) {
                    ("GET", "/gh/repos/o/hello/releases") => json(json!([
                        {"tag_name": "v1.1", "draft": false, "prerelease": false, "assets": [
                            {"name": "hello-1.1-1.noarch.rpm", "url": format!("{base}/gh/assets/1"),
                             "browser_download_url": format!("{base}/dl/hello-1.1-1.noarch.rpm")},
                            {"name": "hello-1.1.tar.gz", "url": "x", "browser_download_url": format!("{base}/dl/hello-1.1.tar.gz")}]},
                        {"tag_name": "v1.0", "draft": false, "prerelease": false, "assets": []},
                        {"tag_name": "v9.9", "draft": false, "prerelease": true, "assets": []}
                    ])),
                    ("GET", "/api/v4/projects/g%2Fhello/repository/tags") => {
                        json(json!([{"name": "v1.0"}, {"name": "nightly"}, {"name": "v2.0"}]))
                    }
                    ("POST", "/api/v4/projects/g%2Fhello/trigger/pipeline") => (
                        axum::http::StatusCode::CREATED,
                        axum::Json(json!({"id": 7, "web_url": format!("{base}/g/hello/-/pipelines/7")})),
                    )
                        .into_response(),
                    ("POST", "/gh/repos/o/hello/actions/workflows/build.yml/dispatches") => {
                        if auth.as_deref() != Some("Bearer write-token") {
                            return axum::http::StatusCode::UNAUTHORIZED.into_response();
                        }
                        axum::http::StatusCode::NO_CONTENT.into_response()
                    }
                    ("GET", "/page") => "<a href=hello-1.0-1.noarch.rpm>a</a> <a href=hello-1.2-1.noarch.rpm>b</a>".into_response(),
                    ("GET", p) if p.starts_with("/dl/") => match std::fs::read(fixture("rpm/v2/Packages").join(&p[4..])) {
                        Ok(b) => b.into_response(),
                        Err(_) => axum::http::StatusCode::NOT_FOUND.into_response(),
                    },
                    _ => (axum::http::StatusCode::NOT_FOUND, axum::Json(json!({"message": "Not Found"}))).into_response(),
                }
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, log }
    }

    fn requests(&self, method: &str, path_prefix: &str) -> Vec<(String, String)> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, p, _)| m == method && p.starts_with(path_prefix))
            .map(|(_, p, b)| (p.clone(), b.clone()))
            .collect()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn release_monitors() {
    use reqwest::Method as M;
    let d = start().await;
    let forge = Forge::start().await;
    let f = &forge.url;

    // The repository has hello 1.0.
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(std::fs::read(fixture("rpm/v1/Packages/hello-1.0-1.noarch.rpm")).unwrap())
            .file_name("hello-1.0-1.noarch.rpm"),
    );
    let r = d.api(M::POST, "/api/v1/repositories/local/uploads").multipart(form).send().await.unwrap();
    let j = d.wait_job(r.json::<Value>().await.unwrap()["job"].as_i64().unwrap()).await;
    assert_eq!(j["state"], "succeeded", "{j}");

    let apply = |doc: Value| d.api(M::POST, "/api/v1/apply").json(&doc).send();
    let r = apply(json!({"monitors": {
        "hello-gh": {"repository": "local", "package": "hello",
            "source": {"type": "github-release", "url": "https://github.com/o/hello", "api_url": format!("{f}/gh")},
            "action": {"type": "download", "assets": "\\.rpm$"}},
        "hello-gl": {"repository": "local", "package": "hello", "notify": false,
            "source": {"type": "gitlab-tag", "url": format!("{f}/g/hello")},
            "action": {"type": "gitlab-pipeline", "ref": "main", "token": "trigger-secret",
                "variables": {"VERSION": "{version}", "TAG": "{tag}"}}},
        "hello-page": {"repository": "local", "package": "hello",
            "source": {"type": "regex", "url": format!("{f}/page"), "pattern": "hello-([0-9.]+)-1"},
            "action": {"type": "github-workflow", "url": "https://github.com/o/hello", "api_url": format!("{f}/gh"),
                "workflow": "build.yml", "ref": "v{version}", "token": "write-token", "inputs": {"version": "{version}"}}},
        "broken": {"repository": "local", "package": "hello",
            "source": {"type": "github-tag", "url": "https://github.com/o/gone", "api_url": format!("{f}/gh")}},
    }}))
    .await
    .unwrap();
    assert_eq!(r.status(), StatusCode::OK, "{}", r.text().await.unwrap());
    let bad = apply(json!({"monitors": {"x": {"repository": "nope", "package": "p",
        "source": {"type": "github-tag", "url": "https://github.com/o/p"}}}}))
    .await
    .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Secrets are sealed in the database and redacted when shown.
    let stored = d.state.runner.context().db.monitor("hello-gl").await.unwrap();
    assert!(!stored.spec.to_string().contains("trigger-secret"));
    let shown: Value = d.api(M::GET, "/api/v1/monitors/hello-gl").send().await.unwrap().json().await.unwrap();
    assert_eq!(shown["spec"]["action"]["token"], "<redacted>");
    let export = d.api(M::GET, "/api/v1/export?format=yaml").send().await.unwrap().text().await.unwrap();
    assert!(export.contains("hello-gl") && !export.contains("trigger-secret"), "{export}");

    let check = |name: &'static str| d.api(M::POST, &format!("/api/v1/monitors/{name}/check")).send();
    let warnings = || async {
        let s: Value = d.api(M::GET, "/api/v1/status").send().await.unwrap().json().await.unwrap();
        s["warnings"].as_array().unwrap().clone()
    };
    let has = |w: &[Value], key: &str| w.iter().any(|x| x["key"] == key);

    // GitHub release, notify: an entry with the action; running it downloads
    // the matching asset and uploads it.
    let m: Value = check("hello-gh").await.unwrap().json().await.unwrap();
    assert_eq!(m["latest_version"], "1.1", "{m}");
    assert_eq!(m["latest_tag"], "v1.1");
    assert_eq!(m["current_version"], "1.0");
    assert_eq!(m["pending"], true);
    let w = warnings().await;
    let e = w.iter().find(|x| x["key"] == "monitor:hello-gh:1.1").unwrap_or_else(|| panic!("{w:?}"));
    assert_eq!(e["action"], "download");
    let r: Value = d.api(M::POST, "/api/v1/monitors/hello-gh/run").send().await.unwrap().json().await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let job: i64 =
        r["result"].as_str().unwrap().rsplit('#').next().unwrap().split(' ').next().unwrap().parse().unwrap();
    let j = d.wait_job(job).await;
    assert_eq!(j["state"], "succeeded", "{j}");
    assert_eq!(j["requested_by"], "monitor:hello-gh");
    let m: Value = d.api(M::GET, "/api/v1/monitors/hello-gh").send().await.unwrap().json().await.unwrap();
    assert_eq!((m["current_version"].as_str(), m["pending"].as_bool()), (Some("1.1"), Some(false)), "{m}");
    assert!(!has(&warnings().await, "monitor:hello-gh:1.1"));
    assert_eq!(forge.requests("GET", "/dl/").len(), 1, "only the .rpm asset");

    // GitLab tags without notify: the pipeline is triggered at the check.
    let m: Value = check("hello-gl").await.unwrap().json().await.unwrap();
    assert_eq!((m["latest_version"].as_str(), m["handled_version"].as_str()), (Some("2.0"), Some("2.0")), "{m}");
    let p = forge.requests("POST", "/api/v4/projects/g%2Fhello/trigger/pipeline");
    assert_eq!(p.len(), 1);
    for part in ["token=trigger-secret", "ref=main", "variables%5BVERSION%5D=2.0", "variables%5BTAG%5D=v2.0"] {
        assert!(p[0].1.contains(part), "{part} in {}", p[0].1);
    }
    assert!(!warnings().await.iter().any(|x| x["monitor"] == "hello-gl"));
    // A second check does not trigger again.
    check("hello-gl").await.unwrap();
    assert_eq!(forge.requests("POST", "/api/v4/projects/").len(), 1);

    // A page: version 1.2 is newer than the repository's 1.1. Acknowledged,
    // the entry goes and the workflow is not started.
    let m: Value = check("hello-page").await.unwrap().json().await.unwrap();
    assert_eq!(m["latest_version"], "1.2", "{m}");
    assert!(has(&warnings().await, "monitor:hello-page:1.2"));
    let r =
        d.api(M::POST, "/api/v1/attention/ack").json(&json!({"key": "monitor:hello-page:1.2"})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    assert!(!has(&warnings().await, "monitor:hello-page:1.2"));
    assert!(forge.requests("POST", "/gh/").is_empty());
    // Started by hand instead: the workflow gets the version.
    let r: Value = d.api(M::POST, "/api/v1/monitors/hello-page/run").send().await.unwrap().json().await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    let wf = forge.requests("POST", "/gh/repos/o/hello/actions/workflows/build.yml/dispatches");
    let body: Value = serde_json::from_str(&wf[0].1).unwrap();
    assert_eq!(body, json!({"ref": "v1.2", "inputs": {"version": "1.2"}}));

    // A failing check is an entry of its own, until acknowledged.
    let m: Value = check("broken").await.unwrap().json().await.unwrap();
    assert!(m["error"].as_str().unwrap().contains("HTTP 404"), "{m}");
    let w = warnings().await;
    let e = w.iter().find(|x| x["kind"] == "monitor_failed").unwrap_or_else(|| panic!("{w:?}"));
    let key = e["key"].as_str().unwrap().to_string();
    d.api(M::POST, "/api/v1/attention/ack").json(&json!({"key": key})).send().await.unwrap();
    assert!(!has(&warnings().await, &key));
    assert_eq!(
        d.api(M::POST, "/api/v1/monitors/broken/run").send().await.unwrap().json::<Value>().await.unwrap()["ok"],
        false
    );

    // Other entries are acknowledged by key as well.
    let r = d.api(M::POST, "/api/v1/attention/ack").json(&json!({"key": ""})).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    let r = d.api(M::DELETE, "/api/v1/monitors/broken").send().await.unwrap();
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let list: Value = d.api(M::GET, "/api/v1/monitors").send().await.unwrap().json().await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 3);
    d.stop.cancel();
}
