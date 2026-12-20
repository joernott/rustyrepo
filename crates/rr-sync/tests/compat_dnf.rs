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
