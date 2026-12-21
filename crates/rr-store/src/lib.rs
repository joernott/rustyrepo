//! Content-addressed blob storage and publication trees.
//!
//! * [`BlobStore`] is the storage abstraction (D2: local file system now,
//!   object storage later). Blobs are keyed by SHA-256 and immutable.
//! * [`LocalStore`] keeps blobs in `<data_dir>/pool/sha256/ab/<sha256>`.
//!   Blobs are made read-only, because publication trees hardlink to them.
//! * [`tree`] materialises publication trees and switches them atomically.
//! * [`gc`] removes blobs that are no longer referenced.

pub mod gc;
mod local;
pub mod tree;

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use rr_core::{Checksum, ChecksumAlgo};

pub use local::LocalStore;

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("I/O error on {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("size mismatch: expected {expected} bytes, got {actual}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("larger than {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: Checksum, actual: Checksum },
    #[error("blob {0} not found")]
    NotFound(String),
    #[error("invalid blob id {0:?}")]
    InvalidId(String),
    #[error(transparent)]
    Path(#[from] rr_core::relpath::RelPathError),
    #[error("{0}")]
    Other(String),
}

impl StoreError {
    pub fn io(path: impl AsRef<Path>) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.as_ref().to_path_buf();
        move |source| Self::Io { path, source }
    }

    /// True for verification failures (as opposed to local I/O problems).
    pub fn is_verification(&self) -> bool {
        matches!(self, Self::SizeMismatch { .. } | Self::ChecksumMismatch { .. } | Self::TooLarge { .. })
    }
}

pub const MAX_UNVERIFIED: u64 = 64 << 20;
pub const MAX_UNSIZED_CHECKSUMMED: u64 = 64 << 30;

/// What a blob is expected to look like. Verified on commit.
#[derive(Debug, Clone, Default)]
pub struct Expect {
    pub size: Option<u64>,
    pub checksum: Option<Checksum>,
    /// Further checksums to compute (returned in [`BlobInfo::checksums`]).
    pub also: Vec<ChecksumAlgo>,
}

impl Expect {
    pub fn none() -> Self {
        Self::default()
    }
    pub fn checksum(c: Checksum) -> Self {
        Self { checksum: Some(c), ..Self::default() }
    }
    pub fn new(size: Option<u64>, checksum: Option<Checksum>) -> Self {
        Self { size, checksum, also: Vec::new() }
    }
    /// Also computes these checksums.
    pub fn with_also(mut self, algos: &[ChecksumAlgo]) -> Self {
        self.also.extend_from_slice(algos);
        self
    }
    /// Most bytes a writer accepts: the expected size; without one 64 GiB
    /// for files with a checksum (installer images) and 64 MiB for files
    /// without (top-level metadata such as `repomd.xml` or `InRelease`), so
    /// that a hostile upstream cannot fill the disk.
    pub fn limit(&self) -> u64 {
        match (self.size, &self.checksum) {
            (Some(s), _) => s,
            (None, Some(_)) => MAX_UNSIZED_CHECKSUMMED,
            (None, None) => MAX_UNVERIFIED,
        }
    }
    fn algos(&self) -> Vec<ChecksumAlgo> {
        self.checksum.iter().map(|c| c.algo).chain(self.also.iter().copied()).collect()
    }
}

/// Result of storing a blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobInfo {
    pub sha256: String,
    pub size: u64,
    /// Whether the blob already existed in the store.
    pub existed: bool,
    /// Checksums other than SHA-256 computed while storing.
    pub checksums: Vec<Checksum>,
}

/// How [`BlobStore::ingest_file`] adds a local file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestMode {
    /// Hardlink (no data copy). The file becomes read-only, because it then
    /// shares its inode with the pool blob.
    Hardlink,
    /// Copy the data.
    Copy,
}

/// Streaming writer for a new blob.
#[async_trait]
pub trait BlobSink: Send {
    async fn write(&mut self, buf: &[u8]) -> Result<()>;
    /// Bytes written so far (including resumed bytes).
    fn written(&self) -> u64;
    /// Verifies against `expect` and stores the blob.
    async fn commit(self: Box<Self>, expect: &Expect) -> Result<BlobInfo>;
    /// Discards everything written.
    async fn abort(self: Box<Self>);
    /// Keeps the partial data so that a later writer with the same key can resume.
    async fn suspend(self: Box<Self>);
}

#[async_trait]
pub trait BlobStore: Send + Sync {
    /// New writer. `resume_key` enables resuming partial downloads: a writer
    /// created with the same key continues where a suspended one stopped.
    async fn writer(&self, expect: &Expect, resume_key: Option<&str>) -> Result<Box<dyn BlobSink>>;

    /// Hashes a local file and adds it to the store. With
    /// [`IngestMode::Hardlink`] no data is copied (rsync staging trees on the
    /// same file system); it falls back to copying across file systems.
    async fn ingest_file(&self, path: &Path, expect: &Expect, mode: IngestMode) -> Result<BlobInfo>;

    async fn exists(&self, sha256: &str) -> Result<bool>;
    async fn size(&self, sha256: &str) -> Result<Option<u64>>;
    async fn read(&self, sha256: &str) -> Result<Vec<u8>>;
    async fn delete(&self, sha256: &str) -> Result<()>;
    /// All blobs with size and modification time.
    async fn list(&self) -> Result<Vec<BlobListing>>;
    /// Local path of a blob, when the store is on the local file system.
    fn local_path(&self, sha256: &str) -> Option<PathBuf>;

    async fn put_bytes(&self, data: &[u8], expect: &Expect) -> Result<BlobInfo> {
        let mut w = self.writer(expect, None).await?;
        w.write(data).await?;
        w.commit(expect).await
    }
}

#[derive(Debug, Clone)]
pub struct BlobListing {
    pub sha256: String,
    pub size: u64,
    pub modified: std::time::SystemTime,
}

pub(crate) fn validate_id(sha256: &str) -> Result<()> {
    if sha256.len() == 64 && sha256.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(StoreError::InvalidId(sha256.to_string()))
    }
}
