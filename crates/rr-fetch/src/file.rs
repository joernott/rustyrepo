//! `file://` transport: reads a local tree (e.g. an NFS mount). Files are
//! copied into the pool, never hardlinked, so changes to the source tree
//! cannot alter stored blobs.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use rr_store::BlobStore;
use tokio::io::AsyncReadExt;

use crate::{FetchError, FetchResult, FileReq, Outcome, Progress, Transport, TransportOptions};

pub struct FileTransport {
    root: PathBuf,
    opts: TransportOptions,
}

impl FileTransport {
    pub fn new(root: &Path, opts: TransportOptions) -> Self {
        Self { root: root.to_path_buf(), opts }
    }
}

#[async_trait]
impl Transport for FileTransport {
    fn describe(&self) -> String {
        format!("file://{}", self.root.display())
    }

    async fn fetch(&self, req: &FileReq, store: &dyn BlobStore, progress: &Progress) -> FetchResult {
        let path = req.path.under(&self.root);
        let mut f = match tokio::fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied) => {
                return Ok(Outcome::Inaccessible { status: None, reason: e.to_string() });
            }
            Err(e) => return Err(FetchError::Transient { path: req.path.to_string(), message: e.to_string() }),
        };
        let mut w = store.writer(&req.expect, None).await?;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = match f.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    w.abort().await;
                    return Err(FetchError::Transient { path: req.path.to_string(), message: e.to_string() });
                }
            };
            if n == 0 {
                break;
            }
            w.write(&buf[..n]).await?;
            progress.add_bytes(n as u64);
        }
        match w.commit(&req.expect).await {
            Ok(info) => Ok(Outcome::Stored(info)),
            Err(e) if e.is_verification() => Err(FetchError::Verification { path: req.path.to_string(), source: e }),
            Err(e) => Err(e.into()),
        }
    }

    async fn fetch_many(
        &self,
        reqs: Vec<FileReq>,
        store: Arc<dyn BlobStore>,
        progress: Arc<Progress>,
    ) -> Vec<(FileReq, FetchResult)> {
        futures_util::stream::iter(reqs)
            .map(|r| {
                let store = store.clone();
                let progress = progress.clone();
                async move {
                    let res = self.fetch(&r, store.as_ref(), &progress).await;
                    let c = if res.is_ok() { &progress.files_done } else { &progress.files_failed };
                    c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    (r, res)
                }
            })
            .buffer_unordered(self.opts.downloads)
            .collect()
            .await
    }
}
