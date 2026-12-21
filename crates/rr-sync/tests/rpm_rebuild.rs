mod common;

use common::{Env, check_repo, fixture, key};
use rr_pgp::KeyAlgo;
use rr_sync::run::{SyncOptions, sync_repository};
use rr_sync::uploads::{remove, upload};
use rr_testkit::http::{Fault, Rule, TestServer};

const UPLOAD_REPO: &str = r#"
[[repository]]
name = "local"
type = "rpm"
strategy = "rebuild"
sources = ["upload"]
signing_key = "ours"
publications = [{ path = "local/el9", follow = "latest" }]
"#;

async fn env_with_key() -> (Env, String) {
    let env = Env::new().await;
    let k =
        rr_sync::keys::generate(&env.ctx, "ours", "Test Repo <repo@example.invalid>", KeyAlgo::Ed25519).await.unwrap();
    (env, k.public_key)
}

fn pkg(v: &str, name: &str) -> std::path::PathBuf {
    fixture(&format!("rpm/{v}/Packages/{name}"))
}

#[tokio::test]
async fn upload_remove_and_republish() {
    let (env, pubkey) = env_with_key().await;
    env.apply(UPLOAD_REPO).await;
    let o = SyncOptions::default();
    let files =
        [pkg("v1", "hello-1.0-1.noarch.rpm"), pkg("v1", "world-2.0-1.noarch.rpm"), pkg("v1", "foo-1.0-1.aarch64.rpm")];
    let r = upload(&env.ctx, "local", &files, "test", false, &o).await.unwrap();
    assert_eq!(r.added.len(), 3);
    let s = r.sync.unwrap();
    assert_eq!(s.packages, 3);
    let dir = env.public("local/el9");
    let (names, texts) = check_repo(&dir, &pubkey);
    assert_eq!(names, ["foo-1.0", "hello-1.0", "world-2.0"]);
    assert!(texts["filelists"].contains("/usr/bin/hello"));
    assert!(texts["other"].contains("Release 1.0"));

    // The same file again changes nothing.
    let r = upload(&env.ctx, "local", &files[..1], "test", false, &o).await.unwrap();
    assert_eq!(r.unchanged.len(), 1);
    assert!(r.sync.is_none());

    let r = upload(&env.ctx, "local", &[pkg("v2", "hello-1.2-1.noarch.rpm")], "test", false, &o).await.unwrap();
    assert_eq!(r.sync.unwrap().packages, 4);
    let r = remove(&env.ctx, "local", &["hello".into()], &o).await.unwrap();
    assert_eq!(r.removed.len(), 2);
    let (names, _) = check_repo(&dir, &pubkey);
    assert_eq!(names, ["foo-1.0", "world-2.0"]);
    assert!(remove(&env.ctx, "local", &["nothing*".into()], &o).await.is_err());

    // A plain sync regenerates from the uploads; header cache is used.
    let s = sync_repository(&env.ctx, "local", &SyncOptions { force: true, ..Default::default() }).await.unwrap();
    assert_eq!(s.packages, 2);

    // Uploaded blobs survive garbage collection.
    rr_sync::maint::gc(&env.ctx, std::time::Duration::ZERO, false).await.unwrap();
    check_repo(&dir, &pubkey);
}

#[tokio::test]
async fn upload_signature_policy() {
    let (env, pubkey) = env_with_key().await;
    let ours = env.dir.path().join("ours.asc");
    std::fs::write(&ours, &pubkey).unwrap();
    let cfg = UPLOAD_REPO.replace(
        "sources = [\"upload\"]",
        &format!("sources = [\"upload\"]\nupload_gpg_keys = [\"{}\"]", ours.display()),
    );
    env.apply(&cfg).await;
    let o = SyncOptions::default();
    let e = upload(&env.ctx, "local", &[pkg("v1", "hello-1.0-1.noarch.rpm")], "t", false, &o).await.unwrap_err();
    assert!(e.to_string().contains("signature"), "{e}");
    let cfg = UPLOAD_REPO
        .replace("sources = [\"upload\"]", &format!("sources = [\"upload\"]\nupload_gpg_keys = [\"{}\"]", key()));
    env.apply(&cfg).await;
    upload(&env.ctx, "local", &[pkg("v1", "hello-1.0-1.noarch.rpm")], "t", false, &o).await.unwrap();
    let e = upload(&env.ctx, "local", &[fixture("keys/test-key.pub.asc")], "t", false, &o).await.unwrap_err();
    assert!(e.to_string().contains("not an RPM"), "{e}");
}

#[tokio::test]
async fn rebuild_from_upstream_matches_createrepo_c() {
    let (env, pubkey) = env_with_key().await;
    let srv = TestServer::start(fixture("rpm/v2")).await;
    srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
    env.apply(&format!(
        r#"
[[remote]]
name = "up"
type = "rpm"
url = "{}"
gpg_keys = ["{}"]
on_inaccessible = "skip"

[[repository]]
name = "rb"
remotes = ["up"]
sources = ["upload"]
strategy = "rebuild"
signing_key = "ours"
filters = {{ exclude = ["world"] }}
publications = [{{ path = "rb", follow = "latest" }}]
"#,
        srv.url(),
        key()
    ))
    .await;
    let r = sync_repository(&env.ctx, "rb", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 4, "{r:?}");
    assert_eq!(r.skipped.len(), 2);
    let (names, texts) = check_repo(&env.public("rb"), &pubkey);
    assert_eq!(names, ["foo-1.0", "hello-1.0", "hello-1.1", "hello-1.2"]);
    // updateinfo is pruned, comps passed through.
    assert!(texts["updateinfo"].contains("TEST-2026:0001") && !texts["updateinfo"].contains("TEST-2026:0002"));
    assert!(texts.contains_key("group"));

    // Our generated records equal createrepo_c's upstream records.
    let ours = records(&texts["primary"]);
    let up = std::fs::read(fixture("rpm/v2/repodata/repomd.xml")).unwrap();
    let md = rr_rpm::repomd::RepoMd::parse_bytes(&up).unwrap();
    let loc = &md.get("primary").unwrap().location;
    let theirs = rr_rpm::compress::decompress(
        &std::fs::read(fixture("rpm/v2").join(loc.as_str())).unwrap(),
        rr_rpm::compress::Compression::Xz,
    )
    .unwrap();
    let theirs = records(&String::from_utf8(theirs).unwrap());
    for (id, rec) in &ours {
        assert_eq!(Some(rec), theirs.get(id), "primary record {id}");
    }

    // Unchanged upstream: nothing to do. An upload changes the token.
    let r = sync_repository(&env.ctx, "rb", &SyncOptions::default()).await.unwrap();
    assert!(!r.changed);
    let u = upload(&env.ctx, "rb", &[pkg("v2", "world-2.0-1.noarch.rpm")], "t", false, &SyncOptions::default())
        .await
        .unwrap();
    assert_eq!(u.sync.unwrap().packages, 5, "uploads bypass the filters");
}

/// Canonical primary records keyed by pkgid (whitespace-insensitive).
fn records(xml: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    rr_rpm::dom::rewrite_records(
        xml.as_bytes(),
        std::io::sink(),
        |_| {},
        |e| {
            let id = e.child("checksum").unwrap().text();
            let mut buf = Vec::new();
            let mut w = quick_xml::Writer::new(&mut buf);
            e.write(&mut w).unwrap();
            let s: String = String::from_utf8(buf).unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
            out.insert(id, s.replace("> <", "><"));
            Ok(false)
        },
    )
    .unwrap();
    out
}

#[tokio::test]
async fn rebuild_from_several_remotes_merges_metadata() {
    let (env, pubkey) = env_with_key().await;
    let base = TestServer::start(fixture("rpm/v1")).await;
    let up = common::vendor_upstream();
    let vendor = TestServer::start(up.path()).await;
    env.apply(&common::combined_config(&base.url(), &vendor.url())).await;
    let r = sync_repository(&env.ctx, "combined", &SyncOptions::default()).await.unwrap();
    // v1's five packages plus hello-1.2 and secret-tool-3.1; world-2.0 only once.
    assert_eq!(r.packages, 7, "{r:?}");
    let dir = env.public("combined");
    let (names, texts) = check_repo(&dir, &pubkey);
    assert_eq!(
        names,
        ["foo-1.0", "hello-1.0", "hello-1.1", "hello-1.2", "secret-tool-3.0", "secret-tool-3.1", "world-2.0"]
    );
    // The vendor package whose path v1 already uses moves below the remote's name.
    assert!(texts["primary"].contains(r#"href="vendor/Packages/hello-1.1-1.noarch.rpm""#), "{}", texts["primary"]);
    assert!(dir.join("vendor/Packages/hello-1.1-1.noarch.rpm").exists());

    // updateinfo: both remotes' advisories, the first remote's on equal ids.
    let ui = &texts["updateinfo"];
    assert!(ui.contains("VENDOR-1") && ui.contains("TEST-2026:0002"), "{ui}");
    assert_eq!(ui.matches("TEST-2026:0001").count(), 1, "{ui}");
    assert!(ui.contains("hello bug fix") && !ui.contains("vendor copy"), "{ui}");

    // comps: groups combined, the first remote's texts win.
    let comps = &texts["group_gz"];
    assert!(comps.contains("<name>Greetings</name>") && !comps.contains("Vendor greetings"), "{comps}");
    assert!(comps.contains("vendor-extra") && comps.contains("<id>vendor</id>"), "{comps}");
    assert_eq!(comps.matches(">hello</packagereq>").count(), 1, "hello is in greetings once: {comps}");
    let md = rr_rpm::RepoMd::parse_bytes(&std::fs::read(dir.join("repodata/repomd.xml")).unwrap()).unwrap();
    assert!(md.get("group").is_some() && md.get("group_gz").is_some());

    // Unchanged upstreams: nothing to do.
    let r = sync_repository(&env.ctx, "combined", &SyncOptions::default()).await.unwrap();
    assert!(!r.changed);
}
