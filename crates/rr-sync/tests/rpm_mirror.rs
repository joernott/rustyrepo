mod common;

use common::{Env, fixture, key, same_file};
use rr_sync::run::{SyncOptions, sync_repository};
use rr_testkit::http::{Fault, Rule, TestServer};

fn config(url: &str, extra_remote: &str) -> String {
    format!(
        r#"
[[remote]]
name = "up"
type = "rpm"
url = "{url}"
gpg_keys = ["{key}"]
retries = 1
{extra_remote}

[[repository]]
name = "el9"
remotes = ["up"]
retention = {{ snapshots = 2 }}
publications = [{{ path = "el9/os", follow = "latest" }}, {{ path = "el9/prod" }}]
"#,
        key = key()
    )
}

#[tokio::test]
async fn mirror_sync_update_and_no_change() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    env.apply(&config(&srv.url(), "")).await;

    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 5);
    assert_eq!(r.published, ["el9/os"]);
    assert!(r.signature.is_some());
    let os = env.public("el9/os");
    assert!(same_file(&os.join("repodata/repomd.xml"), &fixture("rpm/v1/repodata/repomd.xml")));
    assert!(same_file(&os.join("repodata/repomd.xml.asc"), &fixture("rpm/v1/repodata/repomd.xml.asc")));
    assert!(os.join("Packages/secret-tool-3.0-1.x86_64.rpm").exists());
    assert!(!env.public("el9/prod").exists(), "pinned publication is not published automatically");

    // No upstream change: only the top-level files are requested.
    srv.reset_counters();
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert!(!r.changed);
    assert_eq!(srv.hits_matching("Packages/*"), 0);
    assert_eq!(srv.hits_matching("repodata/*-primary.xml.gz"), 0);

    // Upstream update: only new files are downloaded.
    let old_primary = std::fs::read_dir(os.join("repodata"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .find(|n| n.ends_with("-primary.xml.gz"))
        .unwrap();
    srv.set_root(fixture("rpm/v2"));
    srv.reset_counters();
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(r.packages, 7);
    assert_eq!(srv.hits_matching("Packages/*"), 2, "{:?}", srv.request_log());
    assert_eq!(r.reused_files, 5);
    assert!(same_file(&os.join("repodata/repomd.xml"), &fixture("rpm/v2/repodata/repomd.xml")));
    assert!(os.join("Packages/hello-1.2-1.noarch.rpm").exists());
    // The previous generation's metadata stays reachable for clients mid-update.
    assert!(os.join("repodata").join(&old_primary).exists());

    // Promotion of an older snapshot to the pinned publication.
    let snaps = env.ctx.db.snapshots(env.ctx.db.repository("el9").await.unwrap().id).await.unwrap();
    assert_eq!(snaps.len(), 2);
    let first = snaps.last().unwrap().id;
    let prod = env.ctx.db.publication("el9/prod").await.unwrap();
    rr_sync::publish::publish(&env.ctx, &prod, first).await.unwrap();
    assert!(same_file(&env.public("el9/prod/repodata/repomd.xml"), &fixture("rpm/v1/repodata/repomd.xml")));

    // Retention keeps 2 snapshots, but never deletes a published one.
    srv.set_root(fixture("rpm/v1"));
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    let ids: Vec<i64> = env.ctx.db.snapshots(prod.repository_id).await.unwrap().iter().map(|s| s.id).collect();
    assert_eq!(ids.len(), 3, "two newest + the published first one: {ids:?}");
    let second = ids[1];
    srv.set_root(fixture("rpm/v2"));
    sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    let ids: Vec<i64> = env.ctx.db.snapshots(prod.repository_id).await.unwrap().iter().map(|s| s.id).collect();
    assert!(ids.contains(&first), "published snapshot must survive retention: {ids:?}");
    assert!(!ids.contains(&second), "old unpublished snapshot is deleted: {ids:?}");
    assert_eq!(ids.len(), 3);

    // GC removes nothing that is still referenced; published trees stay intact.
    let g = rr_sync::maint::gc(&env.ctx, std::time::Duration::ZERO, false).await.unwrap();
    assert!(g.trees_removed >= 1);
    assert!(os.join("Packages/hello-1.0-1.noarch.rpm").exists());
    assert!(env.public("el9/prod/Packages/hello-1.0-1.noarch.rpm").exists());
    let v = rr_sync::maint::verify_pool(&env.ctx).await.unwrap();
    assert!(v.corrupt.is_empty());
}

#[tokio::test]
async fn bad_signature_keeps_previous_snapshot() {
    let env = Env::new().await;
    let up = tempfile::tempdir().unwrap();
    rr_testkit::copy_dir(&fixture("rpm/v1"), up.path()).unwrap();
    let srv = TestServer::start(up.path()).await;
    env.apply(&config(&srv.url(), "")).await;
    sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();

    // Upstream is updated but the signature does not match.
    rr_testkit::copy_dir(&fixture("rpm/v2"), up.path()).unwrap();
    std::fs::copy(fixture("rpm/v1/repodata/repomd.xml.asc"), up.path().join("repodata/repomd.xml.asc")).unwrap();
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err();
    assert!(e.to_string().contains("signature"), "{e}");
    assert!(same_file(&env.public("el9/os/repodata/repomd.xml"), &fixture("rpm/v1/repodata/repomd.xml")));

    // Unsigned upstream with keys configured is rejected too.
    std::fs::remove_file(up.path().join("repodata/repomd.xml.asc")).unwrap();
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err();
    assert!(e.to_string().contains("not signed"), "{e}");
}

#[tokio::test]
async fn interrupted_sync_resumes_without_redownloading() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    env.apply(&config(&srv.url(), "")).await;
    srv.add_rule(Rule::new("Packages/world-*", Fault::Status(500)));
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err();
    assert!(e.to_string().contains("world-2.0-1.noarch.rpm"), "{e}");
    assert!(!env.public("el9/os").exists(), "nothing is published after a failed first sync");

    srv.clear_rules();
    srv.reset_counters();
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert!(r.changed);
    assert_eq!(srv.hits_matching("Packages/*"), 1, "only the failed package is fetched again");
}

#[tokio::test]
async fn inaccessible_package_fails_mirror() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    srv.add_rule(Rule::new("Packages/secret-*", Fault::Status(403)));
    env.apply(&config(&srv.url(), "")).await;
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("not accessible") && e.contains("prune"), "{e}");
}

#[tokio::test]
async fn basic_auth_upstream() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    srv.require_basic_auth("acme", "s3cret");
    env.apply(&config(&srv.url(), "auth = { type = \"basic\", username = \"acme\", password = \"s3cret\" }")).await;
    // The password is stored sealed.
    let stored = env.ctx.db.remote("up").await.unwrap().spec.to_string();
    assert!(!stored.contains("s3cret") && stored.contains("rrs1:"), "{stored}");
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 5);
    // Re-applying the same file is a no-op.
    let f = rr_core::model::ApplyFile::parse(&config(
        &srv.url(),
        "auth = { type = \"basic\", username = \"acme\", password = \"s3cret\" }",
    ))
    .unwrap();
    let rep = rr_sync::apply::apply(&env.ctx, &f, true).await.unwrap();
    assert_eq!(rep.changed(), 0, "{rep:?}");

    // An exported file (secrets redacted) keeps the stored secret.
    let exported = rr_sync::apply::export(&env.ctx).await.unwrap();
    assert!(toml::to_string(&exported).unwrap().contains("<redacted>"));
    let rep = rr_sync::apply::apply(&env.ctx, &exported, false).await.unwrap();
    assert_eq!(rep.changed(), 0, "{rep:?}");
    let r = rr_sync::probe::probe_remote(&env.ctx, "up").await.unwrap();
    assert!(r.details[0].contains("5 metadata files") && r.details[0].contains("signed"), "{r:?}");
    assert!(!r.transport.contains("s3cret"), "{r:?}");
    // A redacted secret without a stored one is refused.
    let mut other = exported.remotes[0].clone();
    other.name = "other".into();
    let f = rr_core::model::ApplyFile { remotes: vec![other], ..Default::default() };
    let e = rr_sync::apply::apply(&env.ctx, &f, false).await.unwrap_err().to_string();
    assert!(e.contains("redacted"), "{e}");
}

#[tokio::test]
async fn rsync_upstream_with_auth() {
    if !rr_testkit::have_program("rsync") {
        return;
    }
    let env = Env::new().await;
    let up = tempfile::tempdir().unwrap();
    rr_testkit::copy_dir(&fixture("rpm/v1"), up.path()).unwrap();
    let daemon = rr_testkit::rsync::RsyncDaemon::start(up.path(), Some(("acme", "pw"))).unwrap();
    env.apply(&config(&daemon.url(), "auth = { type = \"basic\", username = \"acme\", password = \"pw\" }")).await;
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 5);
    assert!(same_file(&env.public("el9/os/repodata/repomd.xml"), &fixture("rpm/v1/repodata/repomd.xml")));

    // Update upstream (v2 has two more packages); only those are transferred.
    rr_testkit::copy_dir(&fixture("rpm/v2"), up.path()).unwrap();
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 7);
    assert_eq!(r.reused_files, 5, "{r:?}");
    // Stale v1 metadata was removed from staging.
    let staging = env.ctx.paths.staging.join("up/repodata");
    let n = std::fs::read_dir(staging).unwrap().count();
    assert_eq!(n, 7, "repomd.xml + asc + 5 metadata files");
}

#[tokio::test]
async fn import_existing_tree() {
    let env = Env::new().await;
    let r = rr_sync::maint::import_tree(&env.ctx, &fixture("rpm/v1"), rr_store::IngestMode::Copy).await.unwrap();
    assert!(r.files >= 12);
    let srv = TestServer::start(fixture("rpm/v1")).await;
    env.apply(&config(&srv.url(), "")).await;
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert_eq!(srv.hits_matching("Packages/*"), 0, "imported packages are not downloaded");
    assert_eq!(r.downloaded_files, 0);
}

#[tokio::test]
async fn file_upstream() {
    let env = Env::new().await;
    let url = format!("file://{}/", fixture("rpm/v1").display());
    env.apply(&config(&url, "")).await;
    let r = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.packages, 5);
    // file:// copies; the fixture files keep their own inodes and permissions.
    let meta = std::fs::metadata(fixture("rpm/v1/Packages/hello-1.0-1.noarch.rpm")).unwrap();
    assert!(!meta.permissions().readonly());
}
