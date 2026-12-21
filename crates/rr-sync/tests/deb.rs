mod common;

use std::path::Path;

use common::{Env, fixture, key, same_file};
use rr_core::Checksum;
use rr_deb::packages::BinaryEntry;
use rr_deb::release::Release;
use rr_pgp::{KeyAlgo, Keyring};
use rr_rpm::compress::{Compression, decompress};
use rr_sync::run::{SyncOptions, sync_repository};
use rr_sync::uploads::{remove, upload};
use rr_testkit::http::{Fault, Rule, TestServer};

const SUITE: &str = "dists/stable";

fn remote(url: &str, extra: &str) -> String {
    format!(
        r#"
[[remote]]
name = "vendor"
type = "deb"
url = "{url}"
suites = ["stable"]
gpg_keys = ["{key}"]
retries = 1
{extra}
"#,
        key = key()
    )
}

fn repo(strategy: &str, extra: &str) -> String {
    format!(
        r#"
[[repository]]
name = "vendor-deb"
remotes = ["vendor"]
strategy = "{strategy}"
publications = [{{ path = "vendor/deb", follow = "latest" }}]
{extra}
"#
    )
}

async fn env_with_key() -> (Env, String) {
    let env = Env::new().await;
    let k =
        rr_sync::keys::generate(&env.ctx, "ours", "Test Repo <repo@example.invalid>", KeyAlgo::Ed25519).await.unwrap();
    (env, k.public_key)
}

/// Verifies InRelease/Release.gpg with `public_key` and every file listed in
/// Release that is present (and that a compressed variant of every Packages
/// index exists); returns `name_version_arch` per architecture index.
fn check_apt(dir: &Path, suite: &str, public_key: &str) -> Vec<(String, Vec<String>)> {
    let sdir = dir.join(suite);
    let mut ring = Keyring::new();
    ring.add_bytes(public_key.as_bytes(), "k").unwrap();
    let inrel = std::fs::read_to_string(sdir.join("InRelease")).unwrap();
    let (text, _) = rr_pgp::sign::verify_clearsigned(&ring, &inrel).expect("InRelease signature");
    let release_file = std::fs::read(sdir.join("Release")).unwrap();
    assert_eq!(text.trim_end().as_bytes(), release_file.trim_ascii_end(), "InRelease and Release agree");
    ring.verify_detached(&release_file, &std::fs::read(sdir.join("Release.gpg")).unwrap()).expect("Release.gpg");
    let rel = Release::parse(&text).unwrap();
    let mut out = Vec::new();
    for (path, sums) in &rel.files {
        let f = sdir.join(path);
        if let Ok(data) = std::fs::read(&f) {
            assert_eq!(data.len() as u64, sums.size, "{path}");
            let c = sums.strongest().unwrap();
            assert_eq!(&Checksum::of(c.algo, &data), c, "{path}");
            if rel.acquire_by_hash() {
                let dirname = Path::new(path).parent().unwrap();
                let bh = sdir
                    .join(dirname)
                    .join("by-hash/SHA256")
                    .join(&sums.get(rr_core::ChecksumAlgo::Sha256).unwrap().value);
                assert!(bh.exists(), "by-hash for {path}");
            }
        } else {
            assert!(!path.ends_with(".xz") && !path.ends_with(".gz"), "{path} is listed but missing");
        }
        if let Some(base) = path.strip_suffix("/Packages.xz") {
            let data = decompress(&std::fs::read(&f).unwrap(), Compression::Xz).unwrap();
            let mut names = Vec::new();
            for p in rr_deb::deb822::parse_all(&data[..]).unwrap() {
                let e = BinaryEntry::from_paragraph(&p).unwrap();
                let deb = std::fs::read(dir.join(e.filename.as_str())).unwrap();
                assert_eq!(Checksum::of(e.checksum.algo, &deb), e.checksum, "{}", e.filename);
                names.push(format!("{}_{}_{}", e.name, e.version, e.arch));
            }
            names.sort();
            out.push((base.to_string(), names));
        }
    }
    out
}

fn arch<'a>(idx: &'a [(String, Vec<String>)], a: &str) -> &'a [String] {
    &idx.iter().find(|(b, _)| b.ends_with(&format!("/binary-{a}"))).unwrap_or_else(|| panic!("{a}: {idx:?}")).1
}

#[tokio::test]
async fn mirror_follows_upstream() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("deb/v1")).await;
    env.apply(&(remote(&srv.url(), "") + &repo("mirror", ""))).await;
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 5);
    let dir = env.public("vendor/deb");
    for f in ["InRelease", "Release", "Release.gpg", "main/binary-amd64/Packages", "main/Contents-amd64.gz"] {
        assert!(same_file(&dir.join(SUITE).join(f), &fixture("deb/v1").join(SUITE).join(f)), "{f}");
    }
    let upstream_key = std::fs::read_to_string(key()).unwrap();
    let idx = check_apt(&dir, SUITE, &upstream_key);
    assert_eq!(arch(&idx, "arm64"), ["foo_1.0-1_arm64", "hello_1.0-1_all", "hello_1.1-1_all", "world_2.0-1_all"]);
    // Every dependency is satisfied (hello needs world, per architecture).
    let c = rr_sync::closure::closure(&env.ctx, "vendor-deb", None, &[], false).await.unwrap();
    assert_eq!(c.format, "deb");
    assert!(c.checked >= 5 && c.unresolved.is_empty(), "{c:?}");

    // Unchanged upstream: nothing to do.
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(!r.changed);

    // v2 drops the uncompressed Packages files although Release lists them.
    srv.set_root(fixture("deb/v2"));
    srv.reset_counters();
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 7);
    assert_eq!(srv.hits_matching("pool/*"), 2, "only new packages are downloaded: {:?}", srv.request_log());
    assert!(!dir.join(SUITE).join("main/binary-amd64/Packages").exists());
    let idx = check_apt(&dir, SUITE, &upstream_key);
    assert!(arch(&idx, "amd64").contains(&"secret-tool_3.1-1_amd64".to_string()));
    // The previous index stays reachable by hash for clients mid-update.
    let old = fixture("deb/v1/dists/stable/main/binary-amd64/by-hash/SHA256");
    for f in std::fs::read_dir(old).unwrap() {
        let name = f.unwrap().file_name();
        assert!(dir.join(SUITE).join("main/binary-amd64/by-hash/SHA256").join(&name).exists(), "{name:?}");
    }
}

#[tokio::test]
async fn mirror_resign() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("deb/v2")).await;
    env.apply(&(remote(&srv.url(), "") + &repo("mirror", "resign = true\nsigning_key = \"ours\""))).await;
    sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    let dir = env.public("vendor/deb");
    let idx = check_apt(&dir, SUITE, &pubkey);
    assert_eq!(arch(&idx, "amd64").len(), 6);
    assert_eq!(std::fs::read_to_string(dir.join(rr_sync::deb::KEY_FILE)).unwrap(), pubkey);
    // The Release content is upstream's: only the signature changes.
    assert!(same_file(&dir.join(SUITE).join("Release"), &fixture("deb/v2").join(SUITE).join("Release")));
}

#[tokio::test]
async fn upstream_signature_is_checked() {
    let (env, pubkey) = env_with_key().await;
    let wrong = env.dir.path().join("wrong.asc");
    std::fs::write(&wrong, &pubkey).unwrap();
    let srv = TestServer::start(fixture("deb/v1")).await;
    let cfg = remote(&srv.url(), "").replace(&key(), &wrong.display().to_string());
    env.apply(&(cfg + &repo("mirror", ""))).await;
    let e = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.to_lowercase().contains("signature"), "{e}");
    assert!(!env.public("vendor/deb").join(SUITE).exists());
}

#[tokio::test]
async fn prune_partial_access() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("deb/v2")).await;
    srv.add_rule(Rule::new("pool/main/s/*", Fault::Status(403)));
    let extra = "on_inaccessible = \"skip\"\nmax_inaccessible = \"50%\"\narchitectures = [\"amd64\"]";
    env.apply(&(remote(&srv.url(), extra) + &repo("prune", "signing_key = \"ours\""))).await;
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.skipped.len(), 2, "{r:?}");
    assert_eq!(r.packages, 4);
    let dir = env.public("vendor/deb");
    let idx = check_apt(&dir, SUITE, &pubkey);
    assert_eq!(arch(&idx, "amd64"), ["hello_1.0-1_all", "hello_1.1-1_all", "hello_1.2-1_all", "world_2.0-1_all"]);
    assert!(idx.iter().all(|(b, _)| !b.contains("arm64")), "{idx:?}");
    assert_eq!(std::fs::read_to_string(dir.join(rr_sync::deb::KEY_FILE)).unwrap(), pubkey);
    // Contents would list the files of packages we do not have: left out,
    // also from Release.
    assert!(!dir.join(SUITE).join("main/Contents-amd64.gz").exists());
    assert!(!std::fs::read_to_string(dir.join(SUITE).join("Release")).unwrap().contains("Contents-"));

    // No recheck due: unchanged; access granted after expiry: packages appear.
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(!r.changed);
    let old_release = std::fs::read_to_string(dir.join(SUITE).join("Release")).unwrap();
    srv.clear_rules();
    let remote_id = env.ctx.db.remote("vendor").await.unwrap().id;
    env.ctx.db.expire_skips(remote_id).await.unwrap();
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 6);
    check_apt(&dir, SUITE, &pubkey);
    // A client that fetched the old InRelease before the switch still finds
    // every index it lists by hash in the new publication.
    assert_ne!(old_release, std::fs::read_to_string(dir.join(SUITE).join("Release")).unwrap());
    assert_old_indexes_by_hash(&dir, &old_release);
}

fn assert_old_indexes_by_hash(dir: &Path, old_release: &str) {
    let rel = Release::parse(old_release).unwrap();
    assert!(rel.acquire_by_hash());
    let mut n = 0;
    for (path, sums) in &rel.files {
        if !(path.ends_with(".xz") || path.ends_with(".gz")) {
            continue;
        }
        let sha = sums.get(rr_core::ChecksumAlgo::Sha256).unwrap();
        let p = dir.join(SUITE).join(Path::new(path).parent().unwrap()).join("by-hash/SHA256").join(&sha.value);
        let data = std::fs::read(&p).unwrap_or_else(|_| panic!("{path} by hash"));
        assert_eq!(&Checksum::of(sha.algo, &data), sha);
        n += 1;
    }
    assert!(n >= 2, "{n}"); // Packages.gz and .xz
}

#[tokio::test]
async fn prune_fetches_one_variant_per_index() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("deb/v2")).await;
    // Listed in Release but not served (as Ubuntu does with uncompressed files).
    srv.add_rule(Rule::new("dists/stable/main/binary-amd64/Packages.xz", Fault::Status(404)));
    env.apply(&(remote(&srv.url(), "architectures = [\"amd64\"]") + &repo("prune", "signing_key = \"ours\""))).await;
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    // The best variant is tried first; .gz only because .xz is missing.
    assert_eq!(srv.hits("dists/stable/main/binary-amd64/Packages.xz"), 1);
    assert_eq!(srv.hits("dists/stable/main/binary-amd64/Packages.gz"), 1);
    assert_eq!(srv.hits("dists/stable/main/binary-amd64/Packages"), 0, "{:?}", srv.request_log());
    // Contents is not fetched at all.
    assert_eq!(srv.hits_matching("*Contents*"), 0, "{:?}", srv.request_log());
    let idx = check_apt(&env.public("vendor/deb"), SUITE, &pubkey);
    assert!(!arch(&idx, "amd64").is_empty());
}

#[tokio::test]
async fn prune_safeguard_and_filters() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("deb/v2")).await;
    srv.add_rule(Rule::new("pool/*", Fault::Status(404)));
    env.apply(
        &(remote(&srv.url(), "on_inaccessible = \"skip\"\nmax_inaccessible = \"2\"")
            + &repo("prune", "signing_key = \"ours\"")),
    )
    .await;
    let e = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("max_inaccessible"), "{e}");
    assert!(!env.public("vendor/deb").join(SUITE).exists());

    srv.clear_rules();
    let filters = "signing_key = \"ours\"\nfilters = { keep_newest = 1, exclude = [\"world\"] }";
    env.apply(&(remote(&srv.url(), "") + &repo("prune", filters))).await;
    sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    let idx = check_apt(&env.public("vendor/deb"), SUITE, &pubkey);
    assert_eq!(arch(&idx, "amd64"), ["hello_1.2-1_all", "secret-tool_3.1-1_amd64"]);
    assert_eq!(arch(&idx, "arm64"), ["foo_1.0-1_arm64", "hello_1.2-1_all"]);
}

const UPLOAD_REPO: &str = r#"
[[repository]]
name = "local"
type = "deb"
strategy = "rebuild"
sources = ["upload"]
signing_key = "ours"
apt = { suite = "bookworm", component = "internal", origin = "ACME" }
publications = [{ path = "local/deb", follow = "latest" }]
"#;

fn deb(name: &str) -> std::path::PathBuf {
    let first = &name[..1];
    let pkg = name.split('_').next().unwrap();
    fixture(&format!("deb/v2/pool/main/{first}/{pkg}/{name}"))
}

#[tokio::test]
async fn upload_and_remove() {
    let (env, pubkey) = env_with_key().await;
    env.apply(UPLOAD_REPO).await;
    let o = SyncOptions::default();
    let files = [deb("hello_1.0-1_all.deb"), deb("secret-tool_3.1-1_amd64.deb"), deb("foo_1.0-1_arm64.deb")];
    let r = upload(&env.ctx, "local", &files, "test", false, &o).await.unwrap();
    assert_eq!(
        r.added,
        [
            "pool/internal/h/hello/hello_1.0-1_all.deb",
            "pool/internal/s/secret-tool/secret-tool_3.1-1_amd64.deb",
            "pool/internal/f/foo/foo_1.0-1_arm64.deb"
        ]
    );
    let dir = env.public("local/deb");
    let idx = check_apt(&dir, "dists/bookworm", &pubkey);
    assert_eq!(arch(&idx, "amd64"), ["hello_1.0-1_all", "secret-tool_3.1-1_amd64"]);
    assert_eq!(arch(&idx, "arm64"), ["foo_1.0-1_arm64", "hello_1.0-1_all"]);
    let rel = std::fs::read_to_string(dir.join("dists/bookworm/Release")).unwrap();
    assert!(rel.contains("Origin: ACME") && rel.contains("Components: internal"), "{rel}");

    let r = upload(&env.ctx, "local", &files[..1], "test", false, &o).await.unwrap();
    assert_eq!(r.unchanged.len(), 1);
    assert!(r.sync.is_none());

    let r = remove(&env.ctx, "local", &["secret-*".into()], &o).await.unwrap();
    assert_eq!(r.removed.len(), 1);
    let idx = check_apt(&dir, "dists/bookworm", &pubkey);
    assert_eq!(arch(&idx, "amd64"), ["hello_1.0-1_all"]);
    assert!(remove(&env.ctx, "local", &["nothing".into()], &o).await.is_err());

    // upload_gpg_keys cannot be used for APT.
    env.apply(&UPLOAD_REPO.replace("signing_key", &format!("upload_gpg_keys = [\"{}\"]\nsigning_key", key()))).await;
    assert!(
        upload(&env.ctx, "local", &files[..1], "test", false, &o)
            .await
            .unwrap_err()
            .to_string()
            .contains("upload_gpg_keys")
    );
}

/// Strategy `hosted`: our own packages, no upstream. A newer version does
/// not push the older one out of the index, so clients can still install it
/// (`apt install hello=1.0-1`).
#[tokio::test]
async fn hosted_keeps_older_versions() {
    let (env, pubkey) = env_with_key().await;
    let hosted = UPLOAD_REPO.replace("strategy = \"rebuild\"\nsources = [\"upload\"]", "strategy = \"hosted\"");
    assert!(hosted.contains("hosted"));
    env.apply(&hosted).await;
    let o = SyncOptions::default();
    upload(&env.ctx, "local", &[deb("hello_1.0-1_all.deb")], "test", false, &o).await.unwrap();
    let r = upload(&env.ctx, "local", &[deb("hello_1.2-1_all.deb")], "test", false, &o).await.unwrap();
    assert_eq!(r.added, ["pool/internal/h/hello/hello_1.2-1_all.deb"]);
    assert!(r.replaced.is_empty());
    let dir = env.public("local/deb");
    let idx = check_apt(&dir, "dists/bookworm", &pubkey);
    assert_eq!(arch(&idx, "amd64"), ["hello_1.0-1_all", "hello_1.2-1_all"]);
    assert!(dir.join("pool/internal/h/hello/hello_1.0-1_all.deb").exists());

    // The old version goes when it is removed, not before.
    remove(&env.ctx, "local", &["hello_1.0-1_all.deb".into()], &o).await.unwrap();
    assert_eq!(arch(&check_apt(&dir, "dists/bookworm", &pubkey), "amd64"), ["hello_1.2-1_all"]);
}

/// Debian mirrors publish InRelease as a symlink into by-hash; rsync must
/// fetch the target.
#[tokio::test]
async fn rsync_upstream_with_symlinks() {
    if !rr_testkit::have_program("rsync") {
        return;
    }
    let env = Env::new().await;
    let up = tempfile::tempdir().unwrap();
    rr_testkit::copy_dir(&fixture("deb/v1"), up.path()).unwrap();
    let suite = up.path().join(SUITE);
    std::fs::rename(suite.join("InRelease"), suite.join("InRelease.real")).unwrap();
    std::os::unix::fs::symlink("InRelease.real", suite.join("InRelease")).unwrap();
    let daemon = rr_testkit::rsync::RsyncDaemon::start(up.path(), None).unwrap();
    env.apply(&(remote(&daemon.url(), "") + &repo("mirror", ""))).await;
    let r = sync_repository(&env.ctx, "vendor-deb", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 5);
    let dir = env.public("vendor/deb");
    assert!(same_file(&dir.join(SUITE).join("InRelease"), &fixture("deb/v1").join(SUITE).join("InRelease")));
    check_apt(&dir, SUITE, &std::fs::read_to_string(key()).unwrap());
}
