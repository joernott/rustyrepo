#![allow(dead_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rr_core::{Checksum, ChecksumAlgo};
use rr_pgp::Keyring;
use rr_rpm::compress::{Compression, decompress};
use rr_rpm::repomd::RepoMd;

use rr_core::config::Config;
use rr_core::model::ApplyFile;
use rr_core::secrets::MasterKey;
use rr_sync::Context;

pub struct Env {
    pub dir: tempfile::TempDir,
    pub ctx: Context,
}

impl Env {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config {
            data_dir: dir.path().join("data"),
            master_key: dir.path().join("master.key"),
            ..Default::default()
        };
        config.sync.downloads_per_sync = 4;
        MasterKey::load_or_create(&config.master_key).unwrap();
        let ctx = Context::open(config).await.unwrap();
        Self { dir, ctx }
    }

    pub async fn apply(&self, toml: &str) {
        let f = ApplyFile::parse(toml).unwrap();
        rr_sync::apply::apply(&self.ctx, &f, false).await.unwrap();
    }

    pub fn public(&self, path: &str) -> PathBuf {
        self.ctx.paths.public.join(path)
    }
}

pub fn fixture(p: &str) -> PathBuf {
    rr_testkit::fixture(p)
}

pub fn key() -> String {
    fixture("keys/test-key.pub.asc").display().to_string()
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    std::fs::read(a).unwrap() == std::fs::read(b).unwrap()
}

/// Checks the signature and every file referenced by repomd.xml; returns
/// the package names in primary.xml and the decompressed metadata by type.
pub fn check_repo(dir: &Path, public_key: &str) -> (Vec<String>, HashMap<String, String>) {
    let repomd = std::fs::read(dir.join("repodata/repomd.xml")).unwrap();
    let asc = std::fs::read(dir.join("repodata/repomd.xml.asc")).unwrap();
    let mut ring = Keyring::new();
    ring.add_bytes(public_key.as_bytes(), "ours").unwrap();
    ring.verify_detached(&repomd, &asc).expect("repomd.xml is signed by our key");
    assert_eq!(std::fs::read_to_string(dir.join("repodata/repomd.xml.key")).unwrap(), public_key);
    let md = RepoMd::parse_bytes(&repomd).unwrap();
    let mut texts = HashMap::new();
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

/// A second upstream next to tests/fixtures/rpm/v1: one new package, one
/// that v1 has too, and another package at a path v1 already uses; its own
/// comps and updateinfo.
pub fn vendor_upstream() -> tempfile::TempDir {
    use rr_rpm::compress::Compression;
    let up = tempfile::tempdir().unwrap();
    let pk = up.path().join("Packages");
    std::fs::create_dir_all(&pk).unwrap();
    std::fs::copy(fixture("rpm/v2/Packages/hello-1.2-1.noarch.rpm"), pk.join("hello-1.2-1.noarch.rpm")).unwrap();
    std::fs::copy(fixture("rpm/v1/Packages/world-2.0-1.noarch.rpm"), pk.join("world-2.0-1.noarch.rpm")).unwrap();
    std::fs::copy(fixture("rpm/v2/Packages/secret-tool-3.1-1.x86_64.rpm"), pk.join("hello-1.1-1.noarch.rpm")).unwrap();
    let comps = up.path().join("comps.xml");
    std::fs::write(
        &comps,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<comps>
  <group><id>greetings</id><name>Vendor greetings</name><packagelist>
    <packagereq type="mandatory">hello</packagereq><packagereq type="optional">vendor-extra</packagereq>
  </packagelist></group>
  <group><id>vendor</id><name>Vendor tools</name><packagelist><packagereq>secret-tool</packagereq></packagelist></group>
</comps>"#,
    )
    .unwrap();
    let opts = rr_rpm::createrepo::Options { groupfile: Some(comps), ..Default::default() };
    rr_rpm::createrepo::createrepo(up.path(), &opts).unwrap();
    // updateinfo: one advisory for the new package, one id that v1 uses too.
    let ui = r#"<?xml version="1.0" encoding="UTF-8"?>
<updates>
  <update type="enhancement"><id>VENDOR-1</id><title>hello 1.2</title><pkglist><collection short="v">
    <package name="hello" version="1.2" release="1" epoch="0" arch="noarch"><filename>hello-1.2-1.noarch.rpm</filename></package>
  </collection></pkglist></update>
  <update type="bugfix"><id>TEST-2026:0001</id><title>vendor copy</title><pkglist><collection short="v">
    <package name="hello" version="1.2" release="1" epoch="0" arch="noarch"><filename>hello-1.2-1.noarch.rpm</filename></package>
  </collection></pkglist></update>
</updates>"#;
    let repodata = up.path().join("repodata");
    let d = rr_rpm::createrepo::write_md_file(&repodata, "updateinfo", "updateinfo.xml", Compression::Gz, 1, |w| {
        w.write_all(ui.as_bytes())
    })
    .unwrap();
    let mut md = rr_rpm::RepoMd::parse_bytes(&std::fs::read(repodata.join("repomd.xml")).unwrap()).unwrap();
    md.data.push(d);
    std::fs::write(repodata.join("repomd.xml"), md.to_xml()).unwrap();
    up
}

/// Repository `combined`: rebuild from remotes `base` (v1, signed) and
/// `vendor`, published at `combined`.
pub fn combined_config(base: &str, vendor: &str) -> String {
    format!(
        r#"
[[remote]]
name = "base"
type = "rpm"
url = "{base}"
gpg_keys = ["{}"]

[[remote]]
name = "vendor"
type = "rpm"
url = "{vendor}"

[[repository]]
name = "combined"
remotes = ["base", "vendor"]
strategy = "rebuild"
signing_key = "ours"
publications = [{{ path = "combined", follow = "latest" }}]
"#,
        key()
    )
}
