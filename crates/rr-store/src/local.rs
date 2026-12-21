use std::path::{Path, PathBuf};

use async_trait::async_trait;
use rr_core::checksum::MultiHasher;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{BlobInfo, BlobListing, BlobSink, BlobStore, Expect, IngestMode, Result, StoreError, validate_id};

/// Blob store on the local file system.
#[derive(Debug, Clone)]
pub struct LocalStore {
    pool: PathBuf,
    tmp: PathBuf,
}

impl LocalStore {
    /// `pool` and `tmp` must be on the same file system (atomic rename).
    pub fn new(pool: &Path, tmp: &Path) -> Result<Self> {
        for d in [pool.join("sha256"), tmp.join("partial")] {
            std::fs::create_dir_all(&d).map_err(StoreError::io(&d))?;
        }
        Ok(Self { pool: pool.to_path_buf(), tmp: tmp.to_path_buf() })
    }

    pub fn blob_path(&self, sha256: &str) -> PathBuf {
        self.pool.join("sha256").join(&sha256[..2]).join(sha256)
    }

    fn partial_path(&self, key: &str) -> PathBuf {
        // The key may be a URL; hash it to get a safe file name.
        let h = rr_core::Checksum::of(rr_core::ChecksumAlgo::Sha256, key.as_bytes());
        self.tmp.join("partial").join(h.value)
    }

    fn new_tmp_path(&self) -> Result<PathBuf> {
        let mut r = [0u8; 12];
        getrandom::fill(&mut r).map_err(|e| StoreError::Other(format!("rng: {e}")))?;
        Ok(self.tmp.join(format!("blob-{}", hex::encode(r))))
    }

    /// Moves a verified temp file into the pool. Returns whether it existed.
    async fn install(&self, tmp: &Path, sha256: &str) -> Result<bool> {
        let dest = self.blob_path(sha256);
        if fs::try_exists(&dest).await.map_err(StoreError::io(&dest))? {
            let _ = fs::remove_file(tmp).await;
            return Ok(true);
        }
        let dir = dest.parent().expect("blob path has parent");
        fs::create_dir_all(dir).await.map_err(StoreError::io(dir))?;
        set_readonly(tmp).await?;
        fs::rename(tmp, &dest).await.map_err(StoreError::io(&dest))?;
        Ok(false)
    }
}

async fn set_readonly(path: &Path) -> Result<()> {
    let mut perm = fs::metadata(path).await.map_err(StoreError::io(path))?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        perm.set_mode(0o444);
    }
    #[cfg(not(unix))]
    perm.set_readonly(true);
    fs::set_permissions(path, perm).await.map_err(StoreError::io(path))
}

fn verify(expect: &Expect, hasher: MultiHasher) -> Result<(String, u64, Vec<rr_core::Checksum>)> {
    let (sha256, extra, size) = hasher.finalize();
    if let Some(exp) = expect.size
        && exp != size
    {
        return Err(StoreError::SizeMismatch { expected: exp, actual: size });
    }
    if let Some(exp) = &expect.checksum {
        let actual = if exp.algo == rr_core::ChecksumAlgo::Sha256 {
            sha256.clone()
        } else {
            extra
                .iter()
                .find(|c| c.algo == exp.algo)
                .cloned()
                .ok_or_else(|| StoreError::Other(format!("{} was not computed", exp.algo)))?
        };
        if &actual != exp {
            return Err(StoreError::ChecksumMismatch { expected: exp.clone(), actual });
        }
    }
    Ok((sha256.value, size, extra))
}

/// Opens and exclusively locks a resumable partial file. Returns None if
/// another writer holds it. The lock lives as long as the file handle, so
/// nobody can append to the file while (or after) it is moved into the
/// pool; the inode check catches a file that was renamed into the pool
/// between our open and our lock.
async fn open_partial(path: PathBuf) -> Result<Option<(PathBuf, fs::File)>> {
    tokio::task::spawn_blocking(move || -> Result<Option<(PathBuf, fs::File)>> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).map_err(StoreError::io(d))?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)
            .map_err(StoreError::io(&path))?;
        if file.try_lock().is_err() {
            return Ok(None);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mine = file.metadata().map_err(StoreError::io(&path))?;
            match std::fs::metadata(&path) {
                Ok(now) if now.ino() == mine.ino() && now.dev() == mine.dev() => {}
                _ => return Ok(None),
            }
        }
        Ok(Some((path, fs::File::from_std(file))))
    })
    .await
    .map_err(|e| StoreError::Other(e.to_string()))?
}

struct LocalSink {
    store: LocalStore,
    path: PathBuf,
    file: fs::File,
    hasher: MultiHasher,
    limit: u64,
}

#[async_trait]
impl BlobSink for LocalSink {
    async fn write(&mut self, buf: &[u8]) -> Result<()> {
        if self.hasher.size().saturating_add(buf.len() as u64) > self.limit {
            return Err(StoreError::TooLarge { limit: self.limit });
        }
        self.file.write_all(buf).await.map_err(StoreError::io(&self.path))?;
        self.hasher.update(buf);
        Ok(())
    }

    fn written(&self) -> u64 {
        self.hasher.size()
    }

    async fn commit(mut self: Box<Self>, expect: &Expect) -> Result<BlobInfo> {
        self.file.flush().await.map_err(StoreError::io(&self.path))?;
        self.file.sync_all().await.map_err(StoreError::io(&self.path))?;
        let hasher = self.hasher.clone();
        match verify(expect, hasher) {
            Ok((sha256, size, checksums)) => {
                let existed = self.store.install(&self.path, &sha256).await?;
                Ok(BlobInfo { sha256, size, existed, checksums })
            }
            Err(e) => {
                let _ = fs::remove_file(&self.path).await;
                Err(e)
            }
        }
    }

    async fn abort(self: Box<Self>) {
        let _ = fs::remove_file(&self.path).await;
    }

    async fn suspend(mut self: Box<Self>) {
        let _ = self.file.flush().await;
    }
}

#[async_trait]
impl BlobStore for LocalStore {
    async fn writer(&self, expect: &Expect, resume_key: Option<&str>) -> Result<Box<dyn BlobSink>> {
        let mut hasher = MultiHasher::new(expect.algos());
        let (path, file) = match resume_key {
            Some(key) => match open_partial(self.partial_path(key)).await? {
                Some((path, mut file)) => {
                    // Re-hash what an earlier attempt already wrote.
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        let n = file.read(&mut buf).await.map_err(StoreError::io(&path))?;
                        if n == 0 {
                            break;
                        }
                        hasher.update(&buf[..n]);
                    }
                    (path, file)
                }
                // Another writer is downloading the same file right now
                // (e.g. two repositories with the same upstream): no resume.
                None => {
                    let path = self.new_tmp_path()?;
                    let file = fs::File::create(&path).await.map_err(StoreError::io(&path))?;
                    (path, file)
                }
            },
            None => {
                let path = self.new_tmp_path()?;
                let file = fs::File::create(&path).await.map_err(StoreError::io(&path))?;
                (path, file)
            }
        };
        Ok(Box::new(LocalSink { store: self.clone(), path, file, hasher, limit: expect.limit() }))
    }

    async fn ingest_file(&self, path: &Path, expect: &Expect, mode: IngestMode) -> Result<BlobInfo> {
        let mut hasher = MultiHasher::new(expect.algos());
        let mut f = fs::File::open(path).await.map_err(StoreError::io(path))?;
        let len = f.metadata().await.map_err(StoreError::io(path))?.len();
        if len > expect.limit() {
            return Err(match expect.size {
                Some(expected) => StoreError::SizeMismatch { expected, actual: len },
                None => StoreError::TooLarge { limit: expect.limit() },
            });
        }
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = f.read(&mut buf).await.map_err(StoreError::io(path))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let (sha256, size, checksums) = verify(expect, hasher)?;
        let dest = self.blob_path(&sha256);
        if fs::try_exists(&dest).await.map_err(StoreError::io(&dest))? {
            return Ok(BlobInfo { sha256, size, existed: true, checksums });
        }
        let dir = dest.parent().expect("blob path has parent");
        fs::create_dir_all(dir).await.map_err(StoreError::io(dir))?;
        let tmp = self.new_tmp_path()?;
        // Hardlink when asked (no copy); fall back to copying across file systems.
        if mode == IngestMode::Copy || fs::hard_link(path, &tmp).await.is_err() {
            fs::copy(path, &tmp).await.map_err(StoreError::io(&tmp))?;
        }
        let existed = self.install(&tmp, &sha256).await?;
        Ok(BlobInfo { sha256, size, existed, checksums })
    }

    async fn exists(&self, sha256: &str) -> Result<bool> {
        validate_id(sha256)?;
        let p = self.blob_path(sha256);
        fs::try_exists(&p).await.map_err(StoreError::io(&p))
    }

    async fn size(&self, sha256: &str) -> Result<Option<u64>> {
        validate_id(sha256)?;
        let p = self.blob_path(sha256);
        match fs::metadata(&p).await {
            Ok(m) => Ok(Some(m.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Io { path: p, source: e }),
        }
    }

    async fn read(&self, sha256: &str) -> Result<Vec<u8>> {
        validate_id(sha256)?;
        let p = self.blob_path(sha256);
        fs::read(&p).await.map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => StoreError::NotFound(sha256.to_string()),
            _ => StoreError::Io { path: p, source: e },
        })
    }

    async fn delete(&self, sha256: &str) -> Result<()> {
        validate_id(sha256)?;
        let p = self.blob_path(sha256);
        match fs::remove_file(&p).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::Io { path: p, source: e }),
        }
    }

    async fn list(&self) -> Result<Vec<BlobListing>> {
        let root = self.pool.join("sha256");
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            for shard in std::fs::read_dir(&root).map_err(StoreError::io(&root))? {
                let shard = shard.map_err(StoreError::io(&root))?;
                if !shard.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                for e in std::fs::read_dir(shard.path()).map_err(StoreError::io(shard.path()))? {
                    let e = e.map_err(StoreError::io(shard.path()))?;
                    let name = e.file_name().to_string_lossy().into_owned();
                    if validate_id(&name).is_err() {
                        continue;
                    }
                    let m = e.metadata().map_err(StoreError::io(e.path()))?;
                    out.push(BlobListing { sha256: name, size: m.len(), modified: last_change(&m) });
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| StoreError::Other(e.to_string()))?
    }

    fn local_path(&self, sha256: &str) -> Option<PathBuf> {
        validate_id(sha256).ok()?;
        Some(self.blob_path(sha256))
    }
}

/// The later of modification and status change time. A blob hardlinked into
/// the pool (`import --link`, rsync staging) keeps the mtime of its source,
/// which may be years old; linking it updates the ctime. Without this, gc
/// would delete such blobs before the first snapshot refers to them.
fn last_change(m: &std::fs::Metadata) -> std::time::SystemTime {
    use std::os::unix::fs::MetadataExt;
    let ctime = u64::try_from(m.ctime()).ok().map(|s| std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
    let mtime = m.modified().unwrap_or(std::time::UNIX_EPOCH);
    ctime.map_or(mtime, |c| c.max(mtime))
}

#[cfg(test)]
mod tests {
    use rr_core::{Checksum, ChecksumAlgo};

    use super::*;

    fn store() -> (tempfile::TempDir, LocalStore) {
        let d = tempfile::tempdir().unwrap();
        let s = LocalStore::new(&d.path().join("pool"), &d.path().join("tmp")).unwrap();
        (d, s)
    }

    #[tokio::test]
    async fn put_dedup_and_read() {
        let (_d, s) = store();
        let a = s.put_bytes(b"hello", &Expect::none()).await.unwrap();
        assert!(!a.existed);
        assert_eq!(a.size, 5);
        let b = s.put_bytes(b"hello", &Expect::none()).await.unwrap();
        assert!(b.existed);
        assert_eq!(s.read(&a.sha256).await.unwrap(), b"hello");
        assert_eq!(s.list().await.unwrap().len(), 1);
        let perm = std::fs::metadata(s.blob_path(&a.sha256)).unwrap().permissions();
        assert!(perm.readonly());
    }

    #[tokio::test]
    async fn verifies_expectations() {
        let (d, s) = store();
        let good = Checksum::of(ChecksumAlgo::Sha1, b"data");
        s.put_bytes(b"data", &Expect::new(Some(4), Some(good.clone()))).await.unwrap();
        let err = s.put_bytes(b"datX", &Expect::checksum(good)).await.unwrap_err();
        assert!(err.is_verification());
        let err = s.put_bytes(b"data", &Expect::new(Some(5), None)).await.unwrap_err();
        assert!(matches!(err, StoreError::SizeMismatch { .. }));
        // No temp files left behind.
        let left: Vec<_> = std::fs::read_dir(d.path().join("tmp"))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file())
            .collect();
        assert!(left.is_empty());
    }

    /// Two downloads of the same file at the same time (two repositories with
    /// the same upstream) must not share the resume file: one would append to
    /// the other's file after it was moved into the pool.
    #[tokio::test]
    async fn concurrent_writers_same_key() {
        let (_d, s) = store();
        let exp = Expect::checksum(Checksum::of(ChecksumAlgo::Sha256, b"abcdef"));
        let mut w1 = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        let mut w2 = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        w1.write(b"abcdef").await.unwrap();
        w2.write(b"abc").await.unwrap();
        let i1 = w1.commit(&exp).await.unwrap();
        w2.write(b"def").await.unwrap();
        let i2 = w2.commit(&exp).await.unwrap();
        assert!(i2.existed);
        assert_eq!(s.read(&i1.sha256).await.unwrap(), b"abcdef");
        // A writer that opened the partial file just before it was moved into
        // the pool does not lock and append to the pool file.
        let mut w3 = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        w3.write(b"abc").await.unwrap();
        w3.suspend().await;
        let path = s.partial_path("http://x/a.rpm");
        let early = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::fs::rename(&path, s.tmp.join("moved")).unwrap();
        drop(early);
        let w4 = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        assert_eq!(w4.written(), 0);
    }

    #[tokio::test]
    async fn resume_partial() {
        let (_d, s) = store();
        let exp = Expect::checksum(Checksum::of(ChecksumAlgo::Sha256, b"abcdef"));
        let mut w = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        w.write(b"abc").await.unwrap();
        w.suspend().await;
        let mut w = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        assert_eq!(w.written(), 3);
        w.write(b"def").await.unwrap();
        let info = w.commit(&exp).await.unwrap();
        assert_eq!(info.size, 6);
        // The partial file is consumed.
        let w = s.writer(&exp, Some("http://x/a.rpm")).await.unwrap();
        assert_eq!(w.written(), 0);
        w.abort().await;
    }

    #[tokio::test]
    async fn ingest_hardlinks() {
        let (d, s) = store();
        let f = d.path().join("staging.rpm");
        std::fs::write(&f, b"package").unwrap();
        let info =
            s.ingest_file(&f, &Expect::none().with_also(&[ChecksumAlgo::Sha1]), IngestMode::Hardlink).await.unwrap();
        assert_eq!(info.checksums, vec![Checksum::of(ChecksumAlgo::Sha1, b"package")]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let a = std::fs::metadata(&f).unwrap();
            let b = std::fs::metadata(s.blob_path(&info.sha256)).unwrap();
            assert_eq!(a.ino(), b.ino(), "blob must be a hardlink of the staging file");
        }
        assert!(s.ingest_file(&f, &Expect::none(), IngestMode::Hardlink).await.unwrap().existed);
        let g = d.path().join("copy.rpm");
        std::fs::write(&g, b"copied").unwrap();
        let info = s.ingest_file(&g, &Expect::none(), IngestMode::Copy).await.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let a = std::fs::metadata(&g).unwrap();
            let b = std::fs::metadata(s.blob_path(&info.sha256)).unwrap();
            assert_ne!(a.ino(), b.ino(), "copy mode must not share the inode");
            assert!(!a.permissions().readonly());
        }
    }

    #[tokio::test]
    async fn rejects_bad_ids() {
        let (_d, s) = store();
        assert!(s.exists("../../etc/passwd").await.is_err());
        assert!(s.local_path("ABC").is_none());
    }
}
