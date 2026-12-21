//! Real-client compatibility: apt updates from, verifies and downloads from a
//! published repository (signed-by our key). Needs apt-get, so it is ignored
//! by default: `cargo test -p rr-sync --test compat_apt -- --ignored`.

mod common;

use common::{Env, fixture, key};
use rr_sync::run::{SyncOptions, sync_repository};
use rr_testkit::http::{Fault, Rule, TestServer};

fn apt(url: &str, suite: &str, comp: &str, key: &str, arch: &str, pkgs: &[&str]) -> Result<String, String> {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/compat/apt.sh");
    let out = std::process::Command::new(script)
        .args([url, suite, comp, key, arch])
        .args(pkgs)
        .output()
        .map_err(|e| e.to_string())?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    if out.status.success() { Ok(text) } else { Err(text) }
}

async fn apt_async(url: String, suite: &str, comp: &str, key: String, arch: &str, pkgs: &[&str]) -> String {
    let (suite, comp, arch) = (suite.to_string(), comp.to_string(), arch.to_string());
    let pkgs: Vec<String> = pkgs.iter().map(|s| s.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let p: Vec<&str> = pkgs.iter().map(String::as_str).collect();
        apt(&url, &suite, &comp, &key, &arch, &p)
    })
    .await
    .unwrap()
    .unwrap_or_else(|e| panic!("apt failed:\n{e}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs apt-get"]
async fn apt_reads_mirror() {
    let env = Env::new().await;
    let up = TestServer::start(fixture("deb/v2")).await;
    env.apply(&format!(
        "[[remote]]\nname = \"up\"\ntype = \"deb\"\nurl = \"{}\"\nsuites = [\"stable\"]\ngpg_keys = [\"{}\"]\n\n\
         [[repository]]\nname = \"deb\"\nremotes = [\"up\"]\npublications = [{{ path = \"deb\", follow = \"latest\" }}]\n",
        up.url(),
        key()
    ))
    .await;
    sync_repository(&env.ctx, "deb", &SyncOptions::default()).await.unwrap();
    let content = TestServer::start(env.ctx.paths.public.clone()).await;
    let out =
        apt_async(format!("{}deb/", content.url()), "stable", "main", key(), "amd64", &["hello", "secret-tool"]).await;
    assert!(out.contains("hello_1.2-1_all.deb") && out.contains("secret-tool_3.1-1_amd64.deb"), "{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs apt-get"]
async fn apt_reads_pruned_resigned_repo() {
    let env = Env::new().await;
    let k = rr_sync::keys::generate(&env.ctx, "ours", "Repo <repo@example.invalid>", rr_pgp::KeyAlgo::Ed25519)
        .await
        .unwrap();
    let up = TestServer::start(fixture("deb/v2")).await;
    up.add_rule(Rule::new("pool/main/s/*", Fault::Status(403)));
    env.apply(&format!(
        "[[remote]]\nname = \"up\"\ntype = \"deb\"\nurl = \"{}\"\nsuites = [\"stable\"]\ngpg_keys = [\"{}\"]\n\
         on_inaccessible = \"skip\"\n\n\
         [[repository]]\nname = \"deb\"\nremotes = [\"up\"]\nstrategy = \"prune\"\nsigning_key = \"ours\"\n\
         publications = [{{ path = \"deb\", follow = \"latest\" }}]\n",
        up.url(),
        key()
    ))
    .await;
    sync_repository(&env.ctx, "deb", &SyncOptions::default()).await.unwrap();
    let keyfile = env.dir.path().join("ours.asc");
    std::fs::write(&keyfile, &k.public_key).unwrap();
    let content = TestServer::start(env.ctx.paths.public.clone()).await;
    let url = format!("{}deb/", content.url());
    let keyfile = keyfile.display().to_string();
    let out = apt_async(url.clone(), "stable", "main", keyfile.clone(), "amd64", &["hello", "world"]).await;
    assert!(out.contains("hello_1.2-1_all.deb"), "{out}");
    let out = apt_async(url.clone(), "stable", "main", keyfile.clone(), "arm64", &["foo"]).await;
    assert!(out.contains("foo_1.0-1_arm64.deb"), "{out}");
    // The pruned package is not offered.
    let e = tokio::task::spawn_blocking(move || apt(&url, "stable", "main", &keyfile, "amd64", &["secret-tool"]))
        .await
        .unwrap()
        .unwrap_err();
    assert!(e.contains("secret-tool"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs apt-get"]
async fn apt_reads_uploaded_repo() {
    let env = Env::new().await;
    let k = rr_sync::keys::generate(&env.ctx, "ours", "Repo <repo@example.invalid>", rr_pgp::KeyAlgo::Rsa4096)
        .await
        .unwrap();
    env.apply(
        "[[repository]]\nname = \"local\"\ntype = \"deb\"\nstrategy = \"rebuild\"\nsources = [\"upload\"]\n\
         signing_key = \"ours\"\napt = { suite = \"internal\", component = \"tools\" }\n\
         publications = [{ path = \"local\", follow = \"latest\" }]\n",
    )
    .await;
    let files = [
        fixture("deb/v2/pool/main/h/hello/hello_1.2-1_all.deb"),
        fixture("deb/v2/pool/main/w/world/world_2.0-1_all.deb"),
    ];
    rr_sync::uploads::upload(&env.ctx, "local", &files, "test", false, &SyncOptions::default()).await.unwrap();
    let keyfile = env.dir.path().join("ours.asc");
    std::fs::write(&keyfile, &k.public_key).unwrap();
    let content = TestServer::start(env.ctx.paths.public.clone()).await;
    let out = apt_async(
        format!("{}local/", content.url()),
        "internal",
        "tools",
        keyfile.display().to_string(),
        "amd64",
        &["hello", "world"],
    )
    .await;
    assert!(out.contains("world_2.0-1_all.deb"), "{out}");
}
