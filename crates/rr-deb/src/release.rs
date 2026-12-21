//! `Release` / `InRelease` files.

use std::collections::BTreeMap;

use rr_core::{Checksum, ChecksumAlgo, RelPath};

use crate::deb822::{Paragraph, parse_all};
use crate::{DebError, Result};

/// Checksum sections, weakest first.
pub const SECTIONS: [(&str, ChecksumAlgo); 4] = [
    ("MD5Sum", ChecksumAlgo::Md5),
    ("SHA1", ChecksumAlgo::Sha1),
    ("SHA256", ChecksumAlgo::Sha256),
    ("SHA512", ChecksumAlgo::Sha512),
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSums {
    pub size: u64,
    pub sums: Vec<Checksum>,
}

impl FileSums {
    pub fn get(&self, algo: ChecksumAlgo) -> Option<&Checksum> {
        self.sums.iter().find(|c| c.algo == algo)
    }

    /// The strongest checksum (used to verify downloads).
    pub fn strongest(&self) -> Option<&Checksum> {
        self.sums.iter().max_by_key(|c| c.algo.strength())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    /// Header fields without the checksum sections.
    pub header: Paragraph,
    /// Path relative to `dists/<suite>/` → size and checksums.
    pub files: BTreeMap<String, FileSums>,
}

impl Release {
    pub fn parse(text: &str) -> Result<Self> {
        let mut ps = parse_all(text.as_bytes())?;
        if ps.is_empty() {
            return Err(DebError::Invalid("empty Release file".into()));
        }
        let mut header = ps.remove(0);
        let mut files: BTreeMap<String, FileSums> = BTreeMap::new();
        for (name, algo) in SECTIONS {
            let Some(v) = header.remove(name) else { continue };
            for line in v.lines().map(str::trim).filter(|l| !l.is_empty()) {
                let mut it = line.split_whitespace();
                let (Some(hash), Some(size), Some(path), None) = (it.next(), it.next(), it.next(), it.next()) else {
                    return Err(DebError::Invalid(format!("Release {name}: bad line {line:?}")));
                };
                RelPath::new(path)?;
                let size: u64 =
                    size.parse().map_err(|_| DebError::Invalid(format!("Release {name}: bad size {size:?}")))?;
                let e = files.entry(path.to_string()).or_default();
                if e.size != 0 && e.size != size {
                    return Err(DebError::Invalid(format!("Release: conflicting sizes for {path}")));
                }
                e.size = size;
                e.sums.push(Checksum::new(algo, hash)?);
            }
        }
        Ok(Self { header, files })
    }

    pub fn field(&self, name: &str) -> Option<&str> {
        self.header.get(name)
    }

    pub fn list(&self, name: &str) -> Vec<String> {
        self.field(name).map(|v| v.split_whitespace().map(str::to_string).collect()).unwrap_or_default()
    }

    pub fn acquire_by_hash(&self) -> bool {
        self.field("Acquire-By-Hash").is_some_and(|v| v.eq_ignore_ascii_case("yes"))
    }

    /// Serialises with the given checksum sections.
    pub fn to_text(&self, algos: &[ChecksumAlgo]) -> String {
        let mut s = self.header.to_text();
        for (name, algo) in SECTIONS {
            if !algos.contains(&algo) {
                continue;
            }
            let rows: Vec<_> = self.files.iter().filter_map(|(p, f)| f.get(algo).map(|c| (p, f.size, c))).collect();
            if rows.is_empty() {
                continue;
            }
            let width = rows.iter().map(|r| r.1.to_string().len()).max().unwrap_or(1);
            s.push_str(name);
            s.push_str(":\n");
            for (p, size, c) in rows {
                s.push_str(&format!(" {} {size:>width$} {p}\n", c.value));
            }
        }
        s
    }
}

/// RFC 2822 date as used in Release files.
pub fn release_date(unix: i64) -> String {
    jiff::Timestamp::from_second(unix).map(|t| t.strftime("%a, %d %b %Y %H:%M:%S UTC").to_string()).unwrap_or_default()
}

/// Extracts the signed text of a clearsigned message without verifying it
/// (for upstreams configured without keys).
pub fn cleartext(text: &str) -> Result<String> {
    let mut lines = text.lines();
    lines
        .find(|l| l.trim_end() == "-----BEGIN PGP SIGNED MESSAGE-----")
        .ok_or_else(|| DebError::Invalid("not a clearsigned message".into()))?;
    // Armor headers up to the first empty line.
    for l in lines.by_ref() {
        if l.trim().is_empty() {
            break;
        }
    }
    let mut out = Vec::new();
    for l in lines {
        if l.trim_end() == "-----BEGIN PGP SIGNATURE-----" {
            let mut s = out.join("\n");
            s.push('\n');
            return Ok(s);
        }
        out.push(l.strip_prefix("- ").unwrap_or(l).trim_end_matches('\r'));
    }
    Err(DebError::Invalid("clearsigned message without signature".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REL: &str = "Origin: Debian\nLabel: Debian\nSuite: stable\nCodename: trixie\nDate: Sat, 01 Nov 2025 09:00:00 UTC\nAcquire-By-Hash: yes\nArchitectures: all amd64 arm64\nComponents: main contrib\nMD5Sum:\n 0123456789abcdef0123456789abcdef 1234 main/binary-amd64/Packages\n 0123456789abcdef0123456789abcdef  100 main/binary-amd64/Packages.xz\nSHA256:\n 0000000000000000000000000000000000000000000000000000000000000000 1234 main/binary-amd64/Packages\n 1111111111111111111111111111111111111111111111111111111111111111  100 main/binary-amd64/Packages.xz\n";

    #[test]
    fn parses_and_writes() {
        let r = Release::parse(REL).unwrap();
        assert_eq!(r.field("Codename"), Some("trixie"));
        assert!(r.acquire_by_hash());
        assert_eq!(r.list("Architectures"), ["all", "amd64", "arm64"]);
        assert_eq!(r.files.len(), 2);
        let f = &r.files["main/binary-amd64/Packages.xz"];
        assert_eq!(f.size, 100);
        assert_eq!(f.strongest().unwrap().algo, ChecksumAlgo::Sha256);
        assert_eq!(Release::parse(&r.to_text(&[ChecksumAlgo::Md5, ChecksumAlgo::Sha256])).unwrap(), r);
        assert!(Release::parse("SHA256:\n 00 1 ../etc/passwd\n").is_err());
        assert_eq!(release_date(0), "Thu, 01 Jan 1970 00:00:00 UTC");
    }

    #[test]
    fn cleartext_extraction() {
        let msg = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nOrigin: x\n- -dash\n-----BEGIN PGP SIGNATURE-----\nabc\n-----END PGP SIGNATURE-----\n";
        assert_eq!(cleartext(msg).unwrap(), "Origin: x\n-dash\n");
    }
}
