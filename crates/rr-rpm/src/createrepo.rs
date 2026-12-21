//! `createrepo`: generate rpm-md metadata for a directory of packages.

use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;

use rr_core::{Checksum, ChecksumAlgo, Hasher, RelPath};
use serde::{Deserialize, Serialize};

use crate::compress::{Compression, Encoder, HashWriter, decoder};
use crate::generate::{RepoPackage, write_filelists, write_other, write_primary};
use crate::header::{PackageMeta, read_package};
use crate::repomd::{RepoMd, RepoMdData};
use crate::{Result, RpmError};

const CACHE_FILE: &str = ".rustyrepo-cache.zst";

#[derive(Debug, Clone)]
pub struct Options {
    pub compression: Compression,
    /// Reuse metadata of unchanged files (same path, size and mtime).
    pub update: bool,
    /// Keep metadata types we do not generate (updateinfo, modules, …).
    pub keep_extra: bool,
    pub groupfile: Option<PathBuf>,
    pub workers: usize,
    pub revision: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            compression: Compression::Gz,
            update: false,
            keep_extra: false,
            groupfile: None,
            workers: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
            revision: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Summary {
    pub packages: usize,
    pub parsed: usize,
    pub reused: usize,
    pub errors: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    location: String,
    size: u64,
    mtime: u64,
    checksum: String,
    meta: PackageMeta,
}

fn io_err(p: &Path, e: std::io::Error) -> RpmError {
    RpmError::Invalid(format!("{}: {e}", p.display()))
}

/// All `.rpm` files below `dir`, skipping `repodata` and hidden directories.
pub fn scan(dir: &Path) -> Result<Vec<(String, PathBuf, u64, u64)>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| io_err(&d, e))? {
            let e = e.map_err(|e| io_err(&d, e))?;
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let ft = e.file_type().map_err(|err| io_err(&e.path(), err))?;
            let path = e.path();
            if ft.is_dir() {
                if d == dir && name == "repodata" {
                    continue;
                }
                stack.push(path);
            } else if (ft.is_file() || ft.is_symlink()) && name.ends_with(".rpm") {
                let md = std::fs::metadata(&path).map_err(|e| io_err(&path, e))?;
                let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs());
                let rel = path.strip_prefix(dir).unwrap().to_string_lossy().into_owned();
                RelPath::new(&rel)?;
                out.push((rel, path, md.len(), mtime.unwrap_or(0)));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Reads the header and hashes a package file.
pub fn read_rpm_file(path: &Path) -> Result<(PackageMeta, Checksum)> {
    let f = std::fs::File::open(path).map_err(|e| io_err(path, e))?;
    let meta = read_package(BufReader::new(f))?;
    let mut f = std::fs::File::open(path).map_err(|e| io_err(path, e))?;
    let mut h = Hasher::new(ChecksumAlgo::Sha256);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok((meta, h.finalize()))
}

fn load_cache(repodata: &Path) -> HashMap<String, CacheEntry> {
    let Ok(f) = std::fs::File::open(repodata.join(CACHE_FILE)) else { return HashMap::new() };
    let mut data = Vec::new();
    if decoder(f, Compression::Zstd).and_then(|mut r| r.read_to_end(&mut data)).is_err() {
        return HashMap::new();
    }
    serde_json::Deserializer::from_slice(&data)
        .into_iter::<CacheEntry>()
        .map_while(|e| e.ok())
        .map(|e| (e.location.clone(), e))
        .collect()
}

/// Writes one compressed metadata file named `<sha256>-<base><ext>` into `dir`.
pub fn write_md_file(
    dir: &Path,
    data_type: &str,
    base: &str,
    comp: Compression,
    timestamp: u64,
    produce: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
) -> Result<RepoMdData> {
    let tmp = dir.join(format!(".{data_type}.tmp"));
    let file = std::fs::File::create(&tmp).map_err(|e| io_err(&tmp, e))?;
    let inner = HashWriter::new(BufWriter::with_capacity(256 * 1024, file));
    let enc = Encoder::new(inner, comp).map_err(|e| io_err(&tmp, e))?;
    let mut outer = HashWriter::new(enc);
    produce(&mut outer).map_err(|e| io_err(&tmp, e))?;
    let (enc, open_checksum, open_size) = outer.finish();
    let inner = enc.finish().map_err(|e| io_err(&tmp, e))?;
    let (buf, checksum, size) = inner.finish();
    buf.into_inner().map_err(|e| io_err(&tmp, e.into_error()))?.sync_all().map_err(|e| io_err(&tmp, e))?;
    let name = format!("{}-{base}{}", checksum.value, comp.extension());
    std::fs::rename(&tmp, dir.join(&name)).map_err(|e| io_err(&tmp, e))?;
    Ok(RepoMdData {
        data_type: data_type.into(),
        checksum,
        open_checksum: (comp != Compression::None).then_some(open_checksum),
        header_checksum: None,
        location: RelPath::new(&format!("repodata/{name}"))?,
        location_base: None,
        timestamp: Some(timestamp),
        size: Some(size),
        open_size: (comp != Compression::None).then_some(open_size),
        header_size: None,
        database_version: None,
    })
}

pub fn createrepo(dir: &Path, opts: &Options) -> Result<Summary> {
    let files = scan(dir)?;
    let old_repodata = dir.join("repodata");
    let cache = if opts.update { load_cache(&old_repodata) } else { HashMap::new() };
    let mut summary = Summary { packages: 0, ..Default::default() };

    // Parse headers in parallel; reuse cache hits.
    let next = AtomicUsize::new(0);
    type Parsed = std::result::Result<(PackageMeta, Checksum, bool), String>;
    let results: Mutex<Vec<Option<Parsed>>> = Mutex::new((0..files.len()).map(|_| None).collect());
    std::thread::scope(|s| {
        for _ in 0..opts.workers.max(1) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((rel, path, size, mtime)) = files.get(i) else { break };
                    let r = match cache.get(rel) {
                        Some(c) if c.size == *size && c.mtime == *mtime => Checksum::sha256(&c.checksum)
                            .map(|ck| (c.meta.clone(), ck, true))
                            .map_err(|e| e.to_string()),
                        _ => read_rpm_file(path).map(|(m, c)| (m, c, false)).map_err(|e| format!("{rel}: {e}")),
                    };
                    results.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    let mut pkgs = Vec::with_capacity(files.len());
    let mut new_cache = Vec::with_capacity(files.len());
    for ((rel, _, size, mtime), r) in files.iter().zip(results.into_inner().unwrap()) {
        match r.expect("every file processed") {
            Ok((meta, checksum, reused)) => {
                if reused {
                    summary.reused += 1;
                } else {
                    summary.parsed += 1;
                }
                new_cache.push(CacheEntry {
                    location: rel.clone(),
                    size: *size,
                    mtime: *mtime,
                    checksum: checksum.value.clone(),
                    meta: meta.clone(),
                });
                pkgs.push(RepoPackage { meta, checksum, size: *size, time_file: *mtime, location: rel.clone() });
            }
            Err(e) => summary.errors.push(e),
        }
    }
    summary.packages = pkgs.len();

    let now = rr_core::time::now() as u64;
    let new_dir = dir.join(format!(".repodata.{}", std::process::id()));
    if new_dir.exists() {
        std::fs::remove_dir_all(&new_dir).map_err(|e| io_err(&new_dir, e))?;
    }
    std::fs::create_dir(&new_dir).map_err(|e| io_err(&new_dir, e))?;
    let refs: Vec<&RepoPackage> = pkgs.iter().collect();
    let c = opts.compression;
    let mut md = RepoMd {
        revision: Some(opts.revision.clone().unwrap_or_else(|| now.to_string())),
        tags: Vec::new(),
        data: Vec::new(),
    };
    // The three files are independent: write them in parallel.
    let (primary, filelists, other) = std::thread::scope(|s| {
        let p = s.spawn(|| write_md_file(&new_dir, "primary", "primary.xml", c, now, |w| write_primary(w, &refs)));
        let f =
            s.spawn(|| write_md_file(&new_dir, "filelists", "filelists.xml", c, now, |w| write_filelists(w, &refs)));
        let o = write_md_file(&new_dir, "other", "other.xml", c, now, |w| write_other(w, &refs));
        (p.join().expect("primary writer"), f.join().expect("filelists writer"), o)
    });
    md.data = vec![primary?, filelists?, other?];
    if let Some(g) = &opts.groupfile {
        let data = std::fs::read(g).map_err(|e| io_err(g, e))?;
        md.data.push(write_md_file(&new_dir, "group", "comps.xml", Compression::None, now, |w| w.write_all(&data))?);
        md.data.push(write_md_file(&new_dir, &format!("group_{}", ext_name(c)), "comps.xml", c, now, |w| {
            w.write_all(&data)
        })?);
    }
    if opts.keep_extra
        && let Ok(bytes) = std::fs::read(old_repodata.join("repomd.xml"))
    {
        let old = RepoMd::parse_bytes(&bytes)?;
        md.tags = old.tags.clone();
        for d in old.data {
            let t = d.data_type.as_str();
            let generated = matches!(t, "primary" | "filelists" | "other") || t.ends_with("_db") || t.ends_with("_zck");
            if generated || (opts.groupfile.is_some() && t.starts_with("group")) {
                continue;
            }
            let src = dir.join(d.location.as_str());
            let name = d.location.as_str().rsplit('/').next().unwrap().to_string();
            std::fs::copy(&src, new_dir.join(&name)).map_err(|e| io_err(&src, e))?;
            md.data.push(RepoMdData { location: RelPath::new(&format!("repodata/{name}"))?, ..d });
        }
    }
    std::fs::write(new_dir.join("repomd.xml"), md.to_xml()).map_err(|e| io_err(&new_dir, e))?;
    {
        let path = new_dir.join(CACHE_FILE);
        let f = std::fs::File::create(&path).map_err(|e| io_err(&path, e))?;
        let enc = Encoder::new(BufWriter::new(f), Compression::Zstd).map_err(|e| io_err(&path, e))?;
        let mut w = BufWriter::with_capacity(256 * 1024, enc);
        for e in &new_cache {
            serde_json::to_writer(&mut w, e).map_err(|e| RpmError::Invalid(e.to_string()))?;
            w.write_all(b"\n").map_err(|e| io_err(&path, e))?;
        }
        let enc = w.into_inner().map_err(|e| io_err(&path, e.into_error()))?;
        enc.finish().and_then(|mut w| w.flush()).map_err(|e| io_err(&path, e))?;
    }
    let old_tmp = dir.join(format!(".repodata.old.{}", std::process::id()));
    if old_repodata.exists() {
        std::fs::rename(&old_repodata, &old_tmp).map_err(|e| io_err(&old_repodata, e))?;
    }
    std::fs::rename(&new_dir, &old_repodata).map_err(|e| io_err(&new_dir, e))?;
    if old_tmp.exists() {
        std::fs::remove_dir_all(&old_tmp).map_err(|e| io_err(&old_tmp, e))?;
    }
    Ok(summary)
}

fn ext_name(c: Compression) -> &'static str {
    match c {
        Compression::Gz => "gz",
        Compression::Xz => "xz",
        Compression::Zstd => "zst",
        Compression::Bz2 => "bz2",
        Compression::None | Compression::Zck => "xml",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_updates() {
        let d = tempfile::tempdir().unwrap();
        rr_testkit::copy_dir(&rr_testkit::fixture("rpm/v1/Packages"), &d.path().join("Packages")).unwrap();
        let s = createrepo(d.path(), &Options { update: true, ..Default::default() }).unwrap();
        assert_eq!((s.packages, s.parsed, s.reused), (5, 5, 0));
        let md = RepoMd::parse_bytes(&std::fs::read(d.path().join("repodata/repomd.xml")).unwrap()).unwrap();
        for data in &md.data {
            let bytes = std::fs::read(d.path().join(data.location.as_str())).unwrap();
            assert_eq!(Checksum::of(ChecksumAlgo::Sha256, &bytes), data.checksum);
        }
        std::fs::copy(
            rr_testkit::fixture("rpm/v2/Packages/hello-1.2-1.noarch.rpm"),
            d.path().join("Packages/hello-1.2-1.noarch.rpm"),
        )
        .unwrap();
        let s = createrepo(d.path(), &Options { update: true, ..Default::default() }).unwrap();
        assert_eq!((s.packages, s.parsed, s.reused), (6, 1, 5));
        let leftovers: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
