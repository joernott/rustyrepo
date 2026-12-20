#![allow(dead_code)]

use std::path::{Path, PathBuf};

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
