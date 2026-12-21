//! Reading RPM package headers (lead, signature header, main header) without
//! librpm. Only the header is read; the payload is never touched.

use std::io::Read;

use serde::{Deserialize, Serialize};

use crate::{Result, RpmError};

const LEAD_SIZE: usize = 96;
const HEADER_MAGIC: [u8; 8] = [0x8e, 0xad, 0xe8, 0x01, 0, 0, 0, 0];
/// Upper bound for a header's index and data (protects against hostile files).
const MAX_HEADER: u64 = 256 * 1024 * 1024;

mod tag {
    pub const NAME: u32 = 1000;
    pub const VERSION: u32 = 1001;
    pub const RELEASE: u32 = 1002;
    pub const EPOCH: u32 = 1003;
    pub const SUMMARY: u32 = 1004;
    pub const DESCRIPTION: u32 = 1005;
    pub const BUILDTIME: u32 = 1006;
    pub const BUILDHOST: u32 = 1007;
    pub const SIZE: u32 = 1009;
    pub const VENDOR: u32 = 1011;
    pub const LICENSE: u32 = 1014;
    pub const PACKAGER: u32 = 1015;
    pub const GROUP: u32 = 1016;
    pub const URL: u32 = 1020;
    pub const ARCH: u32 = 1022;
    pub const OLDFILENAMES: u32 = 1027;
    pub const FILEMODES: u32 = 1030;
    pub const FILEFLAGS: u32 = 1037;
    pub const SOURCERPM: u32 = 1044;
    pub const ARCHIVESIZE: u32 = 1046;
    pub const PROVIDENAME: u32 = 1047;
    pub const REQUIREFLAGS: u32 = 1048;
    pub const REQUIRENAME: u32 = 1049;
    pub const REQUIREVERSION: u32 = 1050;
    pub const CONFLICTFLAGS: u32 = 1053;
    pub const CONFLICTNAME: u32 = 1054;
    pub const CONFLICTVERSION: u32 = 1055;
    pub const CHANGELOGTIME: u32 = 1080;
    pub const CHANGELOGNAME: u32 = 1081;
    pub const CHANGELOGTEXT: u32 = 1082;
    pub const OBSOLETENAME: u32 = 1090;
    pub const SOURCEPACKAGE: u32 = 1106;
    pub const PROVIDEFLAGS: u32 = 1112;
    pub const PROVIDEVERSION: u32 = 1113;
    pub const OBSOLETEFLAGS: u32 = 1114;
    pub const OBSOLETEVERSION: u32 = 1115;
    pub const DIRINDEXES: u32 = 1116;
    pub const BASENAMES: u32 = 1117;
    pub const DIRNAMES: u32 = 1118;
    pub const LONGSIZE: u32 = 5009;
    pub const RECOMMENDNAME: u32 = 5046;
    pub const RECOMMENDVERSION: u32 = 5047;
    pub const RECOMMENDFLAGS: u32 = 5048;
    pub const SUGGESTNAME: u32 = 5049;
    pub const SUGGESTVERSION: u32 = 5050;
    pub const SUGGESTFLAGS: u32 = 5051;
    pub const SUPPLEMENTNAME: u32 = 5052;
    pub const SUPPLEMENTVERSION: u32 = 5053;
    pub const SUPPLEMENTFLAGS: u32 = 5054;
    pub const ENHANCENAME: u32 = 5055;
    pub const ENHANCEVERSION: u32 = 5056;
    pub const ENHANCEFLAGS: u32 = 5057;
    // Signature header
    pub const SIG_PAYLOADSIZE: u32 = 1007;
    pub const SIG_LONGARCHIVESIZE: u32 = 271;
    pub const SIG_RSA: u32 = 268;
    pub const SIG_DSA: u32 = 267;
    pub const SIG_OPENPGP: u32 = 278;
}

const SENSE_LESS: u32 = 1 << 1;
const SENSE_GREATER: u32 = 1 << 2;
const SENSE_EQUAL: u32 = 1 << 3;
const SENSE_PREREQ: u32 = 1 << 6;
const SENSE_SCRIPT_PRE: u32 = 1 << 9;
const SENSE_SCRIPT_POST: u32 = 1 << 10;
const SENSE_POSTTRANS: u32 = 1 << 5;
const SENSE_PRETRANS: u32 = 1 << 7;
const SENSE_RPMLIB: u32 = 1 << 24;
const FILE_GHOST: u32 = 1 << 6;
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dep {
    pub name: String,
    /// `EQ`, `LT`, `GT`, `LE`, `GE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flags: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel: Option<String>,
    #[serde(default)]
    pub pre: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    File,
    Dir,
    Ghost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub kind: FileKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changelog {
    pub author: String,
    pub date: u64,
    pub text: String,
}

/// Everything the repository metadata needs from a package header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageMeta {
    pub name: String,
    pub arch: String,
    pub epoch: u64,
    pub version: String,
    pub release: String,
    pub summary: String,
    pub description: String,
    pub packager: String,
    pub url: String,
    pub license: String,
    pub vendor: String,
    pub group: String,
    pub buildhost: String,
    pub sourcerpm: String,
    pub time_build: u64,
    pub size_installed: u64,
    pub size_archive: u64,
    pub header_start: u64,
    pub header_end: u64,
    pub provides: Vec<Dep>,
    pub requires: Vec<Dep>,
    pub conflicts: Vec<Dep>,
    pub obsoletes: Vec<Dep>,
    pub recommends: Vec<Dep>,
    pub suggests: Vec<Dep>,
    pub supplements: Vec<Dep>,
    pub enhances: Vec<Dep>,
    pub files: Vec<FileEntry>,
    /// Newest first.
    pub changelogs: Vec<Changelog>,
    /// Signature over the header (binary OpenPGP), if signed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_hex")]
    pub header_signature: Option<Vec<u8>>,
    /// The main header bytes are needed to verify `header_signature`; not cached.
    #[serde(skip)]
    pub header_bytes: Vec<u8>,
}

mod opt_hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Vec<u8>>, s: S) -> Result<S::Ok, S::Error> {
        match v {
            Some(b) => s.serialize_some(&b.iter().map(|x| format!("{x:02x}")).collect::<String>()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<u8>>, D::Error> {
        let s: Option<String> = Option::deserialize(d)?;
        s.map(|s| {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(s.get(i..i + 2).unwrap_or("x"), 16))
                .collect::<Result<Vec<u8>, _>>()
                .map_err(serde::de::Error::custom)
        })
        .transpose()
    }
}

impl PackageMeta {
    pub fn is_source(&self) -> bool {
        self.arch == "src" || self.arch == "nosrc"
    }

    pub fn nevra(&self) -> String {
        if self.epoch == 0 {
            format!("{}-{}-{}.{}", self.name, self.version, self.release, self.arch)
        } else {
            format!("{}-{}:{}-{}.{}", self.name, self.epoch, self.version, self.release, self.arch)
        }
    }

    /// File name as createrepo would place it: `name-version-release.arch.rpm`.
    pub fn file_name(&self) -> String {
        format!("{}-{}-{}.{}.rpm", self.name, self.version, self.release, self.arch)
    }
}

/// A parsed header: index entries and data store.
struct Header {
    entries: Vec<(u32, u32, u32, u32)>,
    data: Vec<u8>,
}

enum Value<'a> {
    Ints(Vec<u64>),
    Strings(Vec<&'a str>),
    Bin(&'a [u8]),
}

impl Header {
    fn read(r: &mut impl Read) -> Result<(Self, u64)> {
        let mut intro = [0u8; 16];
        r.read_exact(&mut intro).map_err(io)?;
        if intro[..8] != HEADER_MAGIC {
            return Err(RpmError::Invalid("bad RPM header magic".into()));
        }
        let n = u32::from_be_bytes(intro[8..12].try_into().unwrap()) as u64;
        let dsize = u32::from_be_bytes(intro[12..16].try_into().unwrap()) as u64;
        if n * 16 + dsize > MAX_HEADER {
            return Err(RpmError::Invalid("RPM header too large".into()));
        }
        // Read instead of allocating the declared sizes up front: a few bytes
        // claiming a 256 MiB header must not cost 256 MiB.
        let read_n = |r: &mut dyn Read, len: u64| -> Result<Vec<u8>> {
            let mut buf = Vec::new();
            r.take(len).read_to_end(&mut buf).map_err(io)?;
            if buf.len() as u64 != len {
                return Err(RpmError::Invalid("truncated RPM header".into()));
            }
            Ok(buf)
        };
        let index = read_n(r, n * 16)?;
        let data = read_n(r, dsize)?;
        let entries = index
            .as_chunks::<16>()
            .0
            .iter()
            .map(|c| {
                let f = |i: usize| u32::from_be_bytes(c[i..i + 4].try_into().unwrap());
                (f(0), f(4), f(8), f(12))
            })
            .collect();
        Ok((Self { entries, data }, 16 + n * 16 + dsize))
    }

    fn get(&self, tag: u32) -> Option<Value<'_>> {
        let &(_, ty, off, count) = self.entries.iter().find(|e| e.0 == tag)?;
        let (off, count) = (off as usize, count as usize);
        let d = self.data.get(off..)?;
        Some(match ty {
            2 | 1 => Value::Ints(d.get(..count)?.iter().map(|&b| b as u64).collect()),
            3 => Value::Ints(
                d.get(..count * 2)?.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c) as u64).collect(),
            ),
            4 => Value::Ints(
                d.get(..count * 4)?.as_chunks::<4>().0.iter().map(|c| u32::from_be_bytes(*c) as u64).collect(),
            ),
            5 => Value::Ints(d.get(..count * 8)?.as_chunks::<8>().0.iter().map(|c| u64::from_be_bytes(*c)).collect()),
            6 | 8 | 9 => {
                let count = if ty == 6 { 1 } else { count };
                // `count` is untrusted; every string takes at least one byte.
                let mut out = Vec::with_capacity(count.min(d.len()));
                let mut rest = d;
                for _ in 0..count {
                    let end = rest.iter().position(|&b| b == 0)?;
                    out.push(std::str::from_utf8(&rest[..end]).unwrap_or(""));
                    rest = &rest[end + 1..];
                }
                Value::Strings(out)
            }
            7 => Value::Bin(d.get(..count)?),
            _ => return None,
        })
    }

    fn string(&self, tag: u32) -> String {
        match self.get(tag) {
            Some(Value::Strings(v)) => v.first().map(|s| s.to_string()).unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn strings(&self, tag: u32) -> Vec<String> {
        match self.get(tag) {
            Some(Value::Strings(v)) => v.into_iter().map(str::to_string).collect(),
            _ => Vec::new(),
        }
    }

    fn ints(&self, tag: u32) -> Vec<u64> {
        match self.get(tag) {
            Some(Value::Ints(v)) => v,
            _ => Vec::new(),
        }
    }

    fn int(&self, tag: u32) -> Option<u64> {
        self.ints(tag).first().copied()
    }

    fn bin(&self, tag: u32) -> Option<Vec<u8>> {
        match self.get(tag) {
            Some(Value::Bin(b)) => Some(b.to_vec()),
            _ => None,
        }
    }

    fn deps(&self, names: u32, flags: u32, versions: u32, requires: bool) -> Vec<Dep> {
        let n = self.strings(names);
        let f = self.ints(flags);
        let v = self.strings(versions);
        let mut out: Vec<Dep> = Vec::with_capacity(n.len());
        for (i, name) in n.into_iter().enumerate() {
            let fl = f.get(i).copied().unwrap_or(0) as u32;
            if requires && (fl & SENSE_RPMLIB != 0 || name.starts_with("rpmlib(")) {
                continue;
            }
            let ver = v.get(i).map(String::as_str).unwrap_or("");
            let flags = match fl & (SENSE_LESS | SENSE_GREATER | SENSE_EQUAL) {
                x if x == SENSE_EQUAL => Some("EQ"),
                x if x == SENSE_LESS => Some("LT"),
                x if x == SENSE_GREATER => Some("GT"),
                x if x == SENSE_LESS | SENSE_EQUAL => Some("LE"),
                x if x == SENSE_GREATER | SENSE_EQUAL => Some("GE"),
                _ => None,
            };
            let (epoch, ver, rel) = if ver.is_empty() { (None, None, None) } else { split_evr_metadata(ver) };
            let pre = requires
                && fl & (SENSE_PREREQ | SENSE_SCRIPT_PRE | SENSE_SCRIPT_POST | SENSE_PRETRANS | SENSE_POSTTRANS) != 0;
            let d = Dep { name, flags: flags.map(str::to_string), epoch, ver, rel, pre };
            // Like createrepo_c, only adjacent duplicate requires are dropped.
            if !requires || out.last() != Some(&d) {
                out.push(d);
            }
        }
        out
    }
}

/// Splits `[epoch:]version[-release]`. The epoch defaults to `0`.
pub fn split_evr(s: &str) -> (Option<String>, Option<String>, Option<String>) {
    let (epoch, rest) = match s.split_once(':') {
        Some((e, r)) if e.bytes().all(|b| b.is_ascii_digit()) && !e.is_empty() => (e, r),
        _ => ("0", s),
    };
    let (ver, rel) = match rest.rsplit_once('-') {
        Some((v, r)) => (v, Some(r.to_string())),
        None => (rest, None),
    };
    (Some(epoch.to_string()), Some(ver.to_string()), rel)
}

/// Like [`split_evr`], but splits the release at the first `-` as createrepo_c
/// does in primary.xml (`2023-07-R1-x` is ver `2023`, rel `07-R1-x`). rpm
/// itself splits at the last one; solvers rejoin `ver-rel`, so both resolve
/// the same.
fn split_evr_metadata(s: &str) -> (Option<String>, Option<String>, Option<String>) {
    let (epoch, rest) = match s.split_once(':') {
        Some((e, r)) if e.bytes().all(|b| b.is_ascii_digit()) && !e.is_empty() => (e, r),
        _ => ("0", s),
    };
    let (ver, rel) = match rest.split_once('-') {
        Some((v, r)) => (v, Some(r.to_string())),
        None => (rest, None),
    };
    (Some(epoch.to_string()), Some(ver.to_string()), rel)
}

fn io(e: std::io::Error) -> RpmError {
    if e.kind() == std::io::ErrorKind::UnexpectedEof {
        RpmError::Invalid("truncated RPM file".into())
    } else {
        RpmError::Invalid(format!("reading RPM: {e}"))
    }
}

/// Reads the lead and both headers of an RPM file.
pub fn read_package(mut r: impl Read) -> Result<PackageMeta> {
    let mut lead = [0u8; LEAD_SIZE];
    r.read_exact(&mut lead).map_err(io)?;
    if lead[..4] != [0xed, 0xab, 0xee, 0xdb] {
        return Err(RpmError::Invalid("not an RPM file".into()));
    }
    let (sig, sig_len) = Header::read(&mut r)?;
    let pad = (8 - sig_len % 8) % 8;
    let mut skip = vec![0u8; pad as usize];
    r.read_exact(&mut skip).map_err(io)?;
    let header_start = LEAD_SIZE as u64 + sig_len + pad;
    let mut raw = Vec::new();
    let (h, h_len) = {
        let mut tee = TeeReader { inner: &mut r, copy: &mut raw };
        Header::read(&mut tee)?
    };
    let header_end = header_start + h_len;

    let name = h.string(tag::NAME);
    if name.is_empty() {
        return Err(RpmError::Invalid("RPM header has no name".into()));
    }
    let sourcerpm = h.string(tag::SOURCERPM);
    let is_src = h.get(tag::SOURCEPACKAGE).is_some() || sourcerpm.is_empty();
    let arch = if is_src {
        if h.string(tag::ARCH) == "nosrc" { "nosrc".into() } else { "src".into() }
    } else {
        h.string(tag::ARCH)
    };

    let modes = h.ints(tag::FILEMODES);
    let fflags = h.ints(tag::FILEFLAGS);
    let paths: Vec<String> = {
        let base = h.strings(tag::BASENAMES);
        if base.is_empty() {
            h.strings(tag::OLDFILENAMES)
        } else {
            let dirs = h.strings(tag::DIRNAMES);
            let idx = h.ints(tag::DIRINDEXES);
            base.iter()
                .enumerate()
                .map(|(i, b)| {
                    let d = idx.get(i).and_then(|&x| dirs.get(x as usize)).map(String::as_str).unwrap_or("");
                    format!("{d}{b}")
                })
                .collect()
        }
    };
    let files: Vec<FileEntry> = paths
        .into_iter()
        .enumerate()
        .map(|(i, path)| {
            // A ghost directory is listed as a directory (createrepo_c).
            let kind = if modes.get(i).is_some_and(|m| *m as u32 & S_IFMT == S_IFDIR) {
                FileKind::Dir
            } else if fflags.get(i).is_some_and(|f| *f as u32 & FILE_GHOST != 0) {
                FileKind::Ghost
            } else {
                FileKind::File
            };
            FileEntry { path, kind }
        })
        .collect();

    let ct = h.ints(tag::CHANGELOGTIME);
    let cn = h.strings(tag::CHANGELOGNAME);
    let cx = h.strings(tag::CHANGELOGTEXT);
    let changelogs = ct
        .iter()
        .zip(cn.iter())
        .zip(cx.iter())
        .map(|((&date, author), text)| Changelog { author: author.clone(), date, text: text.clone() })
        .collect();

    let provides = h.deps(tag::PROVIDENAME, tag::PROVIDEFLAGS, tag::PROVIDEVERSION, false);
    let requires =
        filter_requires(h.deps(tag::REQUIRENAME, tag::REQUIREFLAGS, tag::REQUIREVERSION, true), &provides, &files);
    let header_signature = [tag::SIG_OPENPGP, tag::SIG_RSA, tag::SIG_DSA].iter().find_map(|&t| sig.bin(t));

    Ok(PackageMeta {
        name,
        arch,
        epoch: h.int(tag::EPOCH).unwrap_or(0),
        version: h.string(tag::VERSION),
        release: h.string(tag::RELEASE),
        summary: h.string(tag::SUMMARY),
        description: h.string(tag::DESCRIPTION),
        packager: h.string(tag::PACKAGER),
        url: h.string(tag::URL),
        license: h.string(tag::LICENSE),
        vendor: h.string(tag::VENDOR),
        group: h.string(tag::GROUP),
        buildhost: h.string(tag::BUILDHOST),
        sourcerpm: if is_src { String::new() } else { sourcerpm },
        time_build: h.int(tag::BUILDTIME).unwrap_or(0),
        size_installed: h.int(tag::LONGSIZE).or_else(|| h.int(tag::SIZE)).unwrap_or(0),
        size_archive: sig
            .int(tag::SIG_LONGARCHIVESIZE)
            .or_else(|| sig.int(tag::SIG_PAYLOADSIZE))
            .or_else(|| h.int(tag::ARCHIVESIZE))
            .unwrap_or(0),
        header_start,
        header_end,
        provides,
        requires,
        conflicts: h.deps(tag::CONFLICTNAME, tag::CONFLICTFLAGS, tag::CONFLICTVERSION, false),
        obsoletes: h.deps(tag::OBSOLETENAME, tag::OBSOLETEFLAGS, tag::OBSOLETEVERSION, false),
        recommends: h.deps(tag::RECOMMENDNAME, tag::RECOMMENDFLAGS, tag::RECOMMENDVERSION, false),
        suggests: h.deps(tag::SUGGESTNAME, tag::SUGGESTFLAGS, tag::SUGGESTVERSION, false),
        supplements: h.deps(tag::SUPPLEMENTNAME, tag::SUPPLEMENTFLAGS, tag::SUPPLEMENTVERSION, false),
        enhances: h.deps(tag::ENHANCENAME, tag::ENHANCEFLAGS, tag::ENHANCEVERSION, false),
        files,
        changelogs,
        header_signature,
        header_bytes: raw,
    })
}

/// createrepo_c's requires rules: drop requires the package satisfies
/// itself (same provide, or one of its files), and of all `libc.so.6*`
/// requires keep only the highest GLIBC version, appended at the end.
fn filter_requires(reqs: Vec<Dep>, provides: &[Dep], files: &[FileEntry]) -> Vec<Dep> {
    let own_files: std::collections::HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let glibc = |d: &Dep| -> String {
        d.name.split_once("GLIBC_").map(|(_, r)| r.split(')').next().unwrap_or("").to_string()).unwrap_or_default()
    };
    let mut libc: Option<Dep> = None;
    let mut out = Vec::with_capacity(reqs.len());
    for d in reqs {
        let self_provided = provides
            .iter()
            .any(|p| p.name == d.name && p.flags == d.flags && p.epoch == d.epoch && p.ver == d.ver && p.rel == d.rel);
        if self_provided || own_files.contains(d.name.as_str()) {
            continue;
        }
        if d.name.starts_with("libc.so.6") {
            let better = libc.as_ref().is_none_or(|l| crate::vercmp::rpmvercmp(&glibc(&d), &glibc(l)).is_gt());
            if better {
                libc = Some(d);
            }
            continue;
        }
        out.push(d);
    }
    out.extend(libc);
    out
}

struct TeeReader<'a, R> {
    inner: R,
    copy: &'a mut Vec<u8>,
}

impl<R: Read> Read for TeeReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.copy.extend_from_slice(&buf[..n]);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str) -> PackageMeta {
        let f = std::fs::File::open(rr_testkit::fixture(&format!("rpm/v2/Packages/{name}"))).unwrap();
        read_package(std::io::BufReader::new(f)).unwrap()
    }

    #[test]
    fn reads_fixture_package() {
        let p = pkg("world-2.0-1.noarch.rpm");
        assert_eq!(
            (p.name.as_str(), p.version.as_str(), p.release.as_str(), p.arch.as_str()),
            ("world", "2.0", "1", "noarch")
        );
        assert_eq!(p.epoch, 0);
        assert_eq!(p.sourcerpm, "world-2.0-1.src.rpm");
        assert!(p.files.iter().any(|f| f.path == "/usr/bin/world" && f.kind == FileKind::File));
        assert_eq!(p.changelogs.len(), 1);
        assert!(p.changelogs[0].author.starts_with("Test Vendor"));
        assert!(p.provides.iter().any(|d| d.name == "world" && d.flags.as_deref() == Some("EQ")));
        assert!(p.header_signature.is_some());
        assert!(p.header_start > 96 && p.header_end > p.header_start);
        assert!(p.requires.iter().all(|d| !d.name.starts_with("rpmlib(")));

        let h = pkg("hello-1.2-1.noarch.rpm");
        let w = h.requires.iter().find(|d| d.name == "world").unwrap();
        assert_eq!(
            (w.flags.as_deref(), w.epoch.as_deref(), w.ver.as_deref(), w.rel.as_deref()),
            (Some("GE"), Some("0"), Some("2.0"), None)
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(read_package(&b"not an rpm"[..]).is_err());
        let mut data = std::fs::read(rr_testkit::fixture("rpm/v2/Packages/world-2.0-1.noarch.rpm")).unwrap();
        data.truncate(500);
        assert!(read_package(&data[..]).is_err());
    }

    /// Lead, empty signature header and a main header with the given
    /// (tag, type, offset, count) entries and data.
    fn crafted(entries: &[(u32, u32, u32, u32)], data: &[u8], declared_data: u32) -> Vec<u8> {
        let mut v = vec![0u8; LEAD_SIZE];
        v[..4].copy_from_slice(&[0xed, 0xab, 0xee, 0xdb]);
        v.extend(HEADER_MAGIC);
        v.extend([0u8; 8]);
        v.extend(HEADER_MAGIC);
        v.extend((entries.len() as u32).to_be_bytes());
        v.extend(declared_data.to_be_bytes());
        for &(t, ty, off, n) in entries {
            for x in [t, ty, off, n] {
                v.extend(x.to_be_bytes());
            }
        }
        v.extend(data);
        v
    }

    /// Found by fuzzing: counts and sizes in a header are untrusted and
    /// must not decide how much memory is allocated.
    #[test]
    fn hostile_counts_and_sizes() {
        let name = (tag::NAME, 6, 0, 1);
        let ok = crafted(&[name, (tag::BASENAMES, 8, 0, u32::MAX)], b"x\0", 2);
        let p = read_package(&ok[..]).unwrap();
        assert_eq!(p.name, "x");
        assert!(p.files.is_empty());
        // Declares 200 MiB of data but has two bytes.
        let short = crafted(&[name], b"x\0", 200 << 20);
        assert!(read_package(&short[..]).unwrap_err().to_string().contains("truncated"));
    }

    #[test]
    fn evr() {
        assert_eq!(split_evr("1:2.0-3.el9"), (Some("1".into()), Some("2.0".into()), Some("3.el9".into())));
        assert_eq!(split_evr("2.0"), (Some("0".into()), Some("2.0".into()), None));
        assert_eq!(split_evr("1-2-3"), (Some("0".into()), Some("1-2".into()), Some("3".into())));
        assert_eq!(split_evr_metadata("2023-07-R1-x"), (Some("0".into()), Some("2023".into()), Some("07-R1-x".into())));
    }
}
