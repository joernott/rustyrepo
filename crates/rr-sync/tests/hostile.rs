//! Upstreams that try to exhaust disk or memory, or to make us publish
//! files they did not sign.

mod common;

use common::{Env, fixture};
use rr_rpm::compress::{Compression, compress};
use rr_sync::run::{SyncOptions, sync_repository};
use rr_testkit::http::{Fault, Rule, TestServer};

fn rpm_config(url: &str) -> String {
    format!(
        r#"
[[remote]]
name = "up"
type = "rpm"
url = "{url}"
retries = 0

[[repository]]
name = "el9"
remotes = ["up"]
publications = [{{ path = "el9/os", follow = "latest" }}]
"#
    )
}

/// No files (directories may remain) below the temporary directory.
fn tmp_is_empty(env: &Env) -> bool {
    fn files(p: &std::path::Path) -> Vec<std::path::PathBuf> {
        let Ok(d) = std::fs::read_dir(p) else { return Vec::new() };
        d.flatten().flat_map(|e| if e.path().is_dir() { files(&e.path()) } else { vec![e.path()] }).collect()
    }
    let left = files(&env.ctx.paths.tmp);
    assert!(left.is_empty(), "left in tmp: {left:?}");
    true
}

#[tokio::test]
async fn endless_metadata_is_cut_off() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    srv.add_rule(Rule::new("repodata/repomd.xml", Fault::Endless));
    env.apply(&rpm_config(&srv.url())).await;
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("larger than 67108864 bytes"), "{e}");
    assert!(tmp_is_empty(&env), "the partial download is removed");

    let deb = TestServer::start(fixture("deb/v1")).await;
    deb.add_rule(Rule::new("dists/*/InRelease", Fault::Endless));
    env.apply(&format!(
        "[[remote]]\nname = \"d\"\ntype = \"deb\"\nurl = \"{}\"\nsuites = [\"stable\"]\nretries = 0\n\n\
         [[repository]]\nname = \"deb\"\nremotes = [\"d\"]\n",
        deb.url()
    ))
    .await;
    let e = sync_repository(&env.ctx, "deb", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("larger than"), "{e}");
}

#[tokio::test]
async fn package_larger_than_announced_is_refused() {
    let env = Env::new().await;
    let srv = TestServer::start(fixture("rpm/v1")).await;
    srv.add_rule(Rule::new("Packages/world-*", Fault::Pad(10 << 20)));
    env.apply(&rpm_config(&srv.url())).await;
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("world-2.0-1.noarch.rpm"), "{e}");
    assert!(tmp_is_empty(&env));
    assert!(!env.public("el9/os").exists());
}

/// A primary.xml.gz that inflates far beyond the open-size in repomd.xml.
#[tokio::test]
async fn decompression_bomb_in_primary() {
    let env = Env::new().await;
    let up = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(up.path().join("repodata")).unwrap();
    let mut xml = b"<?xml version=\"1.0\"?><metadata packages=\"1\"><package type=\"rpm\"><name>".to_vec();
    xml.extend(std::iter::repeat_n(b'a', 16 << 20));
    xml.extend_from_slice(b"</name></package></metadata>");
    let gz = compress(&xml, Compression::Gz).unwrap();
    assert!(gz.len() < 100_000);
    std::fs::write(up.path().join("repodata/primary.xml.gz"), &gz).unwrap();
    let sha = rr_sync::rpm::sha256_of(&gz).value;
    let repomd = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<repomd xmlns="http://linux.duke.edu/metadata/repo"><revision>1</revision>
<data type="primary"><checksum type="sha256">{sha}</checksum><location href="repodata/primary.xml.gz"/><size>{}</size><open-size>1000</open-size></data>
</repomd>
"#,
        gz.len()
    );
    std::fs::write(up.path().join("repodata/repomd.xml"), repomd).unwrap();
    let srv = TestServer::start(up.path()).await;
    env.apply(&rpm_config(&srv.url())).await;
    let e = sync_repository(&env.ctx, "el9", &SyncOptions::default()).await.unwrap_err().to_string();
    assert!(e.contains("decompressed data is larger than"), "{e}");
}
