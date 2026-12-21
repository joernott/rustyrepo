//! Real-client compatibility: dnf installs from a published repository with
//! repo_gpgcheck and gpgcheck enabled. Needs dnf and passwordless sudo, so it
//! is ignored by default: `cargo test -p rr-sync --test compat_dnf -- --ignored`.

mod common;

use common::{Env, fixture, key};
use rr_sync::run::{SyncOptions, sync_repository};
use rr_testkit::http::TestServer;

pub fn dnf_install(url: &str, key: &str, pkg: &str) -> Result<String, String> {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/compat/dnf.sh");
    let out = std::process::Command::new("sudo")
        .args(["-n", script.to_str().unwrap(), url, key, pkg])
        .output()
        .map_err(|e| e.to_string())?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(text) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs dnf and sudo"]
async fn dnf_installs_from_mirror() {
    let env = Env::new().await;
    let up = TestServer::start(fixture("rpm/v2")).await;
    env.apply(&format!(
        "[[remote]]\nname = \"up\"\ntype = \"rpm\"\nurl = \"{}\"\ngpg_keys = [\"{}\"]\n\n\
         [[repository]]\nname = \"el9\"\nremotes = [\"up\"]\npublications = [{{ path = \"el9/os\", follow = \"latest\" }}]\n",
        up.url(),
        key()
    ))
    .await;
    sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap();
    let content = TestServer::start(env.ctx.paths.public.clone()).await;
    let url = format!("{}el9/os/", content.url());
    let out = tokio::task::spawn_blocking(move || dnf_install(&url, &key(), "hello")).await.unwrap().unwrap();
    assert!(out.contains("hello-1.2-1.noarch"), "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs dnf and sudo"]
async fn dnf_installs_from_pruned_resigned_repo() {
    let env = Env::new().await;
    let k = rr_sync::keys::generate(&env.ctx, "ours", "Repo <repo@example.invalid>", rr_pgp::KeyAlgo::Rsa4096)
        .await
        .unwrap();
    let up = TestServer::start(fixture("rpm/v2")).await;
    up.require_basic_auth("acme", "s3cret");
    up.add_rule(rr_testkit::http::Rule::new("Packages/secret-*", rr_testkit::http::Fault::Status(403)));
    env.apply(&format!(
        "[[remote]]\nname = \"vendor\"\ntype = \"rpm\"\nurl = \"{}\"\ngpg_keys = [\"{}\"]\n\
         auth = {{ type = \"basic\", username = \"acme\", password = \"s3cret\" }}\non_inaccessible = \"skip\"\n\n\
         [[repository]]\nname = \"vendor\"\nremotes = [\"vendor\"]\nstrategy = \"prune\"\nsigning_key = \"ours\"\n\
         publications = [{{ path = \"vendor/el9\", follow = \"latest\" }}]\n",
        up.url(),
        key()
    ))
    .await;
    let r = sync_repository(&env.ctx, "vendor", &SyncOptions::default()).await.unwrap();
    assert_eq!(r.skipped.len(), 2);
    let ours = env.dir.path().join("ours.asc");
    std::fs::write(&ours, &k.public_key).unwrap();
    let keys = format!("{},{}", ours.display(), key());
    let content = TestServer::start(env.ctx.paths.public.clone()).await;
    let url = format!("{}vendor/el9/", content.url());
    let (u, k2) = (url.clone(), keys.clone());
    let out = tokio::task::spawn_blocking(move || dnf_install(&u, &k2, "hello")).await.unwrap().unwrap();
    assert!(out.contains("hello-1.2-1.noarch"), "{out}");
    // The inaccessible package is not offered.
    let err = tokio::task::spawn_blocking(move || dnf_install(&url, &keys, "secret-tool")).await.unwrap().unwrap_err();
    assert!(err.contains("No match for argument") || err.contains("Unable to find a match"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs dnf and sudo"]
async fn dnf_installs_from_uploaded_repo() {
    let env = Env::new().await;
    let k = rr_sync::keys::generate(&env.ctx, "ours", "Repo <repo@example.invalid>", rr_pgp::KeyAlgo::Rsa4096)
        .await
        .unwrap();
    env.apply(
        "[[repository]]\nname = \"local\"\ntype = \"rpm\"\nstrategy = \"rebuild\"\nsources = [\"upload\"]\n\
         signing_key = \"ours\"\npublications = [{ path = \"local\", follow = \"latest\" }]\n",
    )
    .await;
    let files: Vec<_> = ["hello-1.2-1.noarch.rpm", "world-2.0-1.noarch.rpm"]
        .iter()
        .map(|f| fixture(&format!("rpm/v2/Packages/{f}")))
        .collect();
    rr_sync::uploads::upload(&env.ctx, "local", &files, "test", false, &SyncOptions::default()).await.unwrap();
    let ours = env.dir.path().join("ours.asc");
    std::fs::write(&ours, &k.public_key).unwrap();
    let keys = format!("{},{}", ours.display(), key());
    let content = TestServer::start(env.ctx.paths.public.clone()).await;
    let url = format!("{}local/", content.url());
    // hello requires world: dependency resolution works on our generated metadata.
    let out = tokio::task::spawn_blocking(move || dnf_install(&url, &keys, "hello")).await.unwrap().unwrap();
    assert!(out.contains("hello-1.2-1.noarch"), "{out}");
}
