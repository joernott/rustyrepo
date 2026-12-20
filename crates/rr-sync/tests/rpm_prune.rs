mod common;

use std::collections::HashSet;
use std::path::Path;

use common::{Env, fixture, key, same_file};
use rr_core::{Checksum, ChecksumAlgo};
use rr_pgp::{KeyAlgo, Keyring};
use rr_rpm::compress::{Compression, decompress};
use rr_rpm::repomd::RepoMd;
use rr_sync::run::{SyncOptions, sync_repository};
use rr_testkit::http::{Fault, Rule, TestServer};

const AUTH: &str = r#"auth = { type = "basic", username = "acme", password = "s3cret" }"#;

fn config(url: &str, extra_remote: &str, extra_repo: &str) -> String {
    format!(
        r#"
[[remote]]
name = "vendor"
type = "rpm"
url = "{url}"
gpg_keys = ["{key}"]
retries = 1
{extra_remote}

[[repository]]
name = "vendor-el9"
remotes = ["vendor"]
strategy = "prune"
signing_key = "ours"
publications = [{{ path = "vendor/el9", follow = "latest" }}]
{extra_repo}
"#,
        key = key()
    )
}

async fn env_with_key() -> (Env, String) {
    let env = Env::new().await;
    let k =
        rr_sync::keys::generate(&env.ctx, "ours", "Test Repo <repo@example.invalid>", KeyAlgo::Ed25519).await.unwrap();
    (env, k.public_key)
}

/// Checks the signature and every file referenced by repomd.xml; returns
/// the package names in primary.xml and the decompressed metadata by type.
fn check_repo(dir: &Path, public_key: &str) -> (Vec<String>, std::collections::HashMap<String, String>) {
    let repomd = std::fs::read(dir.join("repodata/repomd.xml")).unwrap();
    let asc = std::fs::read(dir.join("repodata/repomd.xml.asc")).unwrap();
    let mut ring = Keyring::new();
    ring.add_bytes(public_key.as_bytes(), "ours").unwrap();
    ring.verify_detached(&repomd, &asc).expect("repomd.xml is signed by our key");
    assert_eq!(std::fs::read_to_string(dir.join("repodata/repomd.xml.key")).unwrap(), public_key);
    let md = RepoMd::parse_bytes(&repomd).unwrap();
    let mut texts = std::collections::HashMap::new();
    for d in &md.data {
        let data = std::fs::read(dir.join(d.location.as_str())).unwrap();
        assert_eq!(Checksum::of(d.checksum.algo, &data), d.checksum, "{}", d.location);
        assert_eq!(Some(data.len() as u64), d.size, "{}", d.location);
        assert!(!d.data_type.ends_with("_db") && !d.data_type.ends_with("_zck"));
        let comp = Compression::from_path(d.location.as_str());
        if d.data_type != "group" || comp != Compression::None {
            let plain = decompress(&data, comp).unwrap();
            if let Some(oc) = &d.open_checksum {
                assert_eq!(&Checksum::of(oc.algo, &plain), oc, "open checksum of {}", d.location);
                assert_eq!(Some(plain.len() as u64), d.open_size);
            }
            texts.insert(d.data_type.clone(), String::from_utf8(plain).unwrap());
        }
    }
    let pkgs = rr_rpm::primary::parse_all(texts["primary"].as_bytes()).unwrap();
    for p in &pkgs {
        let f = std::fs::read(dir.join(p.location.as_str())).unwrap();
        assert_eq!(Checksum::of(ChecksumAlgo::Sha256, &f), p.checksum);
    }
    let mut names: Vec<String> = pkgs.iter().map(|p| format!("{}-{}", p.name, p.version)).collect();
    names.sort();
    (names, texts)
}

#[tokio::test]
async fn partial_access_vendor_repo() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    srv.require_basic_auth("acme", "s3cret");
    srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
    let extra = format!("{AUTH}\non_inaccessible = \"skip\"\nmax_inaccessible = \"50%\"");
    env.apply(&config(&srv.url(), &extra, "")).await;

    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 4);
    assert_eq!(r.skipped.len(), 1);
    assert!(!r.skipped[0].cached);
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
    assert!(r.warnings[0].contains("secret-tool"));
    let dir = env.public("vendor/el9");
    let (names, texts) = check_repo(&dir, &pubkey);
    assert_eq!(names, ["foo-1.0", "hello-1.0", "hello-1.1", "world-2.0"]);
    assert!(!texts["filelists"].contains("secret"));
    assert!(!texts["other"].contains("secret"));
    assert!(texts["updateinfo"].contains("TEST-2026:0001") && !texts["updateinfo"].contains("TEST-2026:0002"));
    assert!(texts["group"].contains("<comps") || texts.contains_key("group"));
    assert!(!dir.join("Packages/secret-tool-3.0-1.x86_64.rpm").exists());
    let remote_id = env.ctx.db.remote("vendor").await.unwrap().id;
    let skips = env.ctx.db.skip_entries(remote_id).await.unwrap();
    assert_eq!(skips.len(), 1);
    assert_eq!(skips[0].status, Some(403));

    // Re-running: unchanged and no recheck due.
    srv.reset_counters();
    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    assert!(!r.changed);
    // Forced rebuild: the skipped package is not requested again.
    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions { force: true, ..Default::default() }).await.unwrap();
    assert!(r.changed);
    assert_eq!(srv.hits_matching("Packages/*"), 0, "{:?}", srv.request_log());
    assert!(r.skipped[0].cached);
    assert!(r.warnings.is_empty(), "known skips do not warn again: {:?}", r.warnings);

    // Upstream grants access: an expired skip is rechecked and the package appears.
    srv.clear_rules();
    env.ctx.db.expire_skips(remote_id).await.unwrap();
    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed, "a due recheck forces a sync");
    assert_eq!(r.packages, 5);
    assert!(r.skipped.is_empty());
    assert!(env.ctx.db.skip_entries(remote_id).await.unwrap().is_empty());
    let (names, texts) = check_repo(&dir, &pubkey);
    assert!(names.contains(&"secret-tool-3.0".to_string()));
    assert!(texts["updateinfo"].contains("TEST-2026:0002"));
}

#[tokio::test]
async fn too_many_inaccessible_keeps_previous_snapshot() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    env.apply(&config(&srv.url(), "on_inaccessible = \"skip\"\nmax_inaccessible = \"1\"", "")).await;
    sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    let dir = env.public("vendor/el9");
    let before = std::fs::read(dir.join("repodata/repomd.xml")).unwrap();

    srv.set_root(fixture("rpm/v2"));
    srv.add_rule(Rule::new("Packages/*", Fault::Status(404)));
    let e = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("max_inaccessible"), "{e}");
    assert_eq!(std::fs::read(dir.join("repodata/repomd.xml")).unwrap(), before);
    check_repo(&dir, &pubkey);
}

#[tokio::test]
async fn prune_without_skip_fails_on_inaccessible() {
    let (env, _) = env_with_key().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
    env.apply(&config(&srv.url(), "", "")).await;
    let e = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("on_inaccessible"), "{e}");
}

#[tokio::test]
async fn filters_and_settings_change() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("rpm/v2")).await;
    let filters = "filters = { architectures = [\"x86_64\"], keep_newest = 1, exclude = [\"world\"] }";
    env.apply(&config(&srv.url(), "", filters)).await;
    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    let (names, _) = check_repo(&env.public("vendor/el9"), &pubkey);
    assert_eq!(names, ["hello-1.2", "secret-tool-3.1"], "{r:?}");
    // Only the packages we keep are downloaded.
    assert_eq!(srv.hits_matching("Packages/*"), 2);

    // Changing the filters rebuilds even though upstream is unchanged.
    env.apply(&config(&srv.url(), "", "")).await;
    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 7);
}

#[tokio::test]
async fn mirror_resign_keeps_metadata_and_replaces_signature() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    let cfg = config(&srv.url(), "", "").replace("strategy = \"prune\"", "strategy = \"mirror\"\nresign = true");
    env.apply(&cfg).await;
    let r = sync_repository(&env.ctx, "vendor-el9", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 5);
    let dir = env.public("vendor/el9");
    assert!(same_file(&dir.join("repodata/repomd.xml"), &fixture("rpm/v1/repodata/repomd.xml")));
    let (names, _) = check_repo(&dir, &pubkey);
    assert_eq!(names.len(), 5);
    let up: HashSet<_> =
        std::fs::read_dir(fixture("rpm/v1/repodata")).unwrap().map(|e| e.unwrap().file_name()).collect();
    for e in std::fs::read_dir(dir.join("repodata")).unwrap() {
        let n = e.unwrap().file_name();
        assert!(up.contains(&n) || n == "repomd.xml.key", "{n:?}");
    }
}

#[tokio::test]
async fn signing_key_is_required_and_protected() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    let f = rr_core::model::ApplyFile::parse(&config(&srv.url(), "", "")).unwrap();
    let e = rr_sync::apply::apply(&env.ctx, &f, false).await.unwrap_err().to_string();
    assert!(e.contains("key generate"), "{e}");
    rr_sync::keys::generate(&env.ctx, "ours", "x <x@example.invalid>", KeyAlgo::Ed25519).await.unwrap();
    rr_sync::apply::apply(&env.ctx, &f, false).await.unwrap();
    let e = rr_sync::keys::delete(&env.ctx, "ours").await.unwrap_err().to_string();
    assert!(e.contains("used by repository vendor-el9"), "{e}");
    // The secret key is stored sealed.
    let row = env.ctx.db.signing_key("ours").await.unwrap();
    assert!(row.secret_key.unwrap().starts_with("rrs1:"));
}
