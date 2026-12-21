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
