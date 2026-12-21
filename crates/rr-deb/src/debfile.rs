//! Reading the control data of `.deb` packages (ar + tar), without dpkg.

use std::io::{BufReader, Read};
use std::path::Path;

use rr_core::{Checksum, ChecksumAlgo, Hasher};
use rr_rpm::compress::{Compression, decoder};

use crate::deb822::{Paragraph, parse_all};
use crate::packages::canonical_order;
use crate::{DebError, Result};

/// Upper bound for control.tar (protects against hostile packages).
const MAX_CONTROL: u64 = 64 * 1024 * 1024;

/// The `control` paragraph of a `.deb`.
pub fn read_control(mut r: impl Read) -> Result<Paragraph> {
    let mut magic = [0u8; 8];
    r.read_exact(&mut magic).map_err(|_| DebError::Invalid("not a .deb (too short)".into()))?;
    if &magic != b"!<arch>\n" {
        return Err(DebError::Invalid("not a .deb (no ar archive)".into()));
    }
    loop {
        let mut h = [0u8; 60];
        if r.read_exact(&mut h).is_err() {
            return Err(DebError::Invalid(".deb has no control.tar member".into()));
        }
        if &h[58..60] != b"`\n" {
            return Err(DebError::Invalid(".deb: bad ar member header".into()));
        }
        let name = String::from_utf8_lossy(&h[..16]).trim_end().trim_end_matches('/').to_string();
        let size: u64 = String::from_utf8_lossy(&h[48..58])
            .trim()
            .parse()
            .map_err(|_| DebError::Invalid(".deb: bad ar member size".into()))?;
        if name.starts_with("control.tar") {
            if size > MAX_CONTROL {
                return Err(DebError::Invalid(".deb: control.tar too large".into()));
            }
            let comp = Compression::from_path(&name);
            let member = (&mut r).take(size);
            let dec = decoder(member, comp)?;
            let mut ar = tar::Archive::new(dec.take(MAX_CONTROL * 4));
            for e in ar.entries()? {
                let e = e?;
                let p = e.path()?.to_string_lossy().into_owned();
                if p == "./control" || p == "control" {
                    let mut text = String::new();
                    e.take(MAX_CONTROL).read_to_string(&mut text)?;
                    let mut ps = parse_all(text.as_bytes())?;
                    if ps.is_empty() {
                        return Err(DebError::Invalid(".deb: empty control file".into()));
                    }
                    return Ok(ps.remove(0));
                }
            }
            return Err(DebError::Invalid(".deb: control.tar has no control file".into()));
        }
        // Skip the member (members are padded to an even size).
        let skip = size + (size % 2);
        std::io::copy(&mut (&mut r).take(skip), &mut std::io::sink())?;
    }
}

/// Checksums used in `Packages` stanzas.
pub struct DebSums {
    pub size: u64,
    pub md5: Checksum,
    pub sha1: Checksum,
    pub sha256: Checksum,
    pub sha512: Checksum,
}

pub fn hash_file(path: &Path) -> Result<DebSums> {
    let mut f = std::fs::File::open(path)?;
    let mut hs: Vec<Hasher> = [ChecksumAlgo::Md5, ChecksumAlgo::Sha1, ChecksumAlgo::Sha256, ChecksumAlgo::Sha512]
        .into_iter()
        .map(Hasher::new)
        .collect();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        for h in &mut hs {
            h.update(&buf[..n]);
        }
    }
    let mut it = hs.into_iter().map(Hasher::finalize);
    Ok(DebSums {
        size,
        md5: it.next().unwrap(),
        sha1: it.next().unwrap(),
        sha256: it.next().unwrap(),
        sha512: it.next().unwrap(),
    })
}

pub fn read_control_file(path: &Path) -> Result<Paragraph> {
    read_control(BufReader::new(std::fs::File::open(path)?))
}

/// A `Packages` stanza for a `.deb` stored at `filename`.
pub fn package_stanza(control: &Paragraph, filename: &str, sums: &DebSums) -> Paragraph {
    let mut p = control.clone();
    for f in ["Filename", "Size", "MD5sum", "SHA1", "SHA256", "SHA512", "Status"] {
        p.remove(f);
    }
    p.set("Filename", filename);
    p.set("Size", sums.size.to_string());
    p.set("MD5sum", sums.md5.value.clone());
    p.set("SHA1", sums.sha1.value.clone());
    p.set("SHA256", sums.sha256.value.clone());
    p.set("SHA512", sums.sha512.value.clone());
    canonical_order(&p)
}

/// Pool path for an uploaded package: `pool/<component>/<prefix>/<source>/<file>`.
pub fn pool_path(component: &str, control: &Paragraph) -> Result<String> {
    let get = |f: &str| control.get(f).ok_or_else(|| DebError::Invalid(format!("control file without {f}")));
    let name = get("Package")?;
    let version = get("Version")?;
    let arch = get("Architecture")?;
    let source = control.get("Source").map(|s| s.split_whitespace().next().unwrap_or(s)).unwrap_or(name);
    let prefix = if source.starts_with("lib") && source.len() > 3 { &source[..4] } else { &source[..1] };
    // The epoch is not part of file names.
    let v = version.split_once(':').map(|(_, v)| v).unwrap_or(version);
    let ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b".+-~_".contains(&b));
    if !ok(name) || !ok(v) || !ok(arch) || !ok(source) {
        return Err(DebError::Invalid(format!("unsafe package name or version: {name} {version} {arch}")));
    }
    Ok(format!("pool/{component}/{prefix}/{source}/{name}_{v}_{arch}.deb"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deb822::parse_all;

    #[test]
    fn stanzas_match_apt_ftparchive() {
        let repo = rr_testkit::fixture("deb/v1");
        let index = std::fs::read_to_string(repo.join("dists/stable/main/binary-amd64/Packages")).unwrap();
        let theirs = parse_all(index.as_bytes()).unwrap();
        assert_eq!(theirs.len(), 4);
        for t in theirs {
            let filename = t.get("Filename").unwrap();
            let path = repo.join(filename);
            let control = read_control_file(&path).unwrap();
            let ours = package_stanza(&control, filename, &hash_file(&path).unwrap());
            assert_eq!(ours, t, "{filename}");
            assert_eq!(pool_path("main", &control).unwrap(), filename);
        }
        assert!(read_control(&b"!<arch>\n"[..]).is_err());
        assert!(read_control(&b"garbage"[..]).is_err());
    }
}
