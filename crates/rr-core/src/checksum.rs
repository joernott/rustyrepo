//! Checksums as used by repository metadata (rpm-md and APT).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::Digest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChecksumAlgo {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl ChecksumAlgo {
    /// Canonical lowercase name as written in rpm-md (`sha256`, `sha1`, …).
    pub fn name(self) -> &'static str {
        match self {
            Self::Md5 => "md5",
            Self::Sha1 => "sha1",
            Self::Sha224 => "sha224",
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }

    /// Length of the hex digest.
    pub fn hex_len(self) -> usize {
        match self {
            Self::Md5 => 32,
            Self::Sha1 => 40,
            Self::Sha224 => 56,
            Self::Sha256 => 64,
            Self::Sha384 => 96,
            Self::Sha512 => 128,
        }
    }

    /// Relative strength, used to pick the best checksum offered by upstream.
    pub fn strength(self) -> u8 {
        match self {
            Self::Md5 => 0,
            Self::Sha1 => 1,
            Self::Sha224 => 2,
            Self::Sha256 => 3,
            Self::Sha384 => 4,
            Self::Sha512 => 5,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ChecksumError {
    #[error("unknown checksum algorithm {0:?}")]
    UnknownAlgo(String),
    #[error("invalid {algo} digest {value:?}")]
    InvalidDigest { algo: &'static str, value: String },
}

impl FromStr for ChecksumAlgo {
    type Err = ChecksumError;

    /// Accepts rpm-md names (`sha` means SHA-1) and APT field names (`MD5Sum`, `SHA256`).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "md5" | "md5sum" => Self::Md5,
            "sha" | "sha1" => Self::Sha1,
            "sha224" => Self::Sha224,
            "sha256" => Self::Sha256,
            "sha384" => Self::Sha384,
            "sha512" => Self::Sha512,
            _ => return Err(ChecksumError::UnknownAlgo(s.to_string())),
        })
    }
}

impl fmt::Display for ChecksumAlgo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A digest together with its algorithm. The value is always lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Checksum {
    pub algo: ChecksumAlgo,
    pub value: String,
}

impl Checksum {
    pub fn new(algo: ChecksumAlgo, value: &str) -> Result<Self, ChecksumError> {
        let value = value.trim().to_ascii_lowercase();
        if value.len() != algo.hex_len() || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ChecksumError::InvalidDigest { algo: algo.name(), value });
        }
        Ok(Self { algo, value })
    }

    pub fn sha256(value: &str) -> Result<Self, ChecksumError> {
        Self::new(ChecksumAlgo::Sha256, value)
    }

    /// Compute the checksum of an in-memory buffer.
    pub fn of(algo: ChecksumAlgo, data: &[u8]) -> Self {
        let mut h = Hasher::new(algo);
        h.update(data);
        h.finalize()
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.algo, self.value)
    }
}

/// Incremental hasher for any supported algorithm. SHA-1/256/384/512 use
/// aws-lc's assembly implementations (about twice as fast as the portable
/// ones on CPUs without SHA extensions).
#[derive(Clone)]
pub enum Hasher {
    Md5(md5::Md5),
    Sha1(aws_lc_rs::digest::Context),
    Sha224(sha2::Sha224),
    Sha256(aws_lc_rs::digest::Context),
    Sha384(aws_lc_rs::digest::Context),
    Sha512(aws_lc_rs::digest::Context),
}

impl Hasher {
    pub fn new(algo: ChecksumAlgo) -> Self {
        match algo {
            ChecksumAlgo::Md5 => Self::Md5(md5::Md5::new()),
            ChecksumAlgo::Sha1 => {
                Self::Sha1(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY))
            }
            ChecksumAlgo::Sha224 => Self::Sha224(sha2::Sha224::new()),
            ChecksumAlgo::Sha256 => Self::Sha256(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA256)),
            ChecksumAlgo::Sha384 => Self::Sha384(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA384)),
            ChecksumAlgo::Sha512 => Self::Sha512(aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA512)),
        }
    }

    pub fn algo(&self) -> ChecksumAlgo {
        match self {
            Self::Md5(_) => ChecksumAlgo::Md5,
            Self::Sha1(_) => ChecksumAlgo::Sha1,
            Self::Sha224(_) => ChecksumAlgo::Sha224,
            Self::Sha256(_) => ChecksumAlgo::Sha256,
            Self::Sha384(_) => ChecksumAlgo::Sha384,
            Self::Sha512(_) => ChecksumAlgo::Sha512,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        match self {
            Self::Md5(h) => h.update(data),
            Self::Sha1(h) | Self::Sha256(h) | Self::Sha384(h) | Self::Sha512(h) => h.update(data),
            Self::Sha224(h) => h.update(data),
        }
    }

    pub fn finalize(self) -> Checksum {
        let algo = self.algo();
        let value = match self {
            Self::Md5(h) => hex::encode(h.finalize()),
            Self::Sha1(h) | Self::Sha256(h) | Self::Sha384(h) | Self::Sha512(h) => hex::encode(h.finish()),
            Self::Sha224(h) => hex::encode(h.finalize()),
        };
        Checksum { algo, value }
    }
}

/// Hashes a stream with SHA-256 (always, for the pool) and optionally with
/// further algorithms (to verify upstream checksums in the same pass).
#[derive(Clone)]
pub struct MultiHasher {
    sha256: Hasher,
    extra: Vec<Hasher>,
    size: u64,
}

impl MultiHasher {
    pub fn new<I: IntoIterator<Item = ChecksumAlgo>>(extra: I) -> Self {
        let mut algos: Vec<ChecksumAlgo> = extra.into_iter().filter(|a| *a != ChecksumAlgo::Sha256).collect();
        algos.sort();
        algos.dedup();
        Self { sha256: Hasher::new(ChecksumAlgo::Sha256), extra: algos.into_iter().map(Hasher::new).collect(), size: 0 }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.sha256.update(data);
        for h in &mut self.extra {
            h.update(data);
        }
        self.size += data.len() as u64;
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Returns the SHA-256 checksum, all extra checksums and the total size.
    pub fn finalize(self) -> (Checksum, Vec<Checksum>, u64) {
        (self.sha256.finalize(), self.extra.into_iter().map(Hasher::finalize).collect(), self.size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        assert_eq!(
            Checksum::of(ChecksumAlgo::Sha256, b"abc").value,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Checksum::of(ChecksumAlgo::Sha1, b"abc").value, "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(Checksum::of(ChecksumAlgo::Md5, b"abc").value, "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn parse_names() {
        assert_eq!("sha".parse::<ChecksumAlgo>().unwrap(), ChecksumAlgo::Sha1);
        assert_eq!("MD5Sum".parse::<ChecksumAlgo>().unwrap(), ChecksumAlgo::Md5);
        assert_eq!("SHA256".parse::<ChecksumAlgo>().unwrap(), ChecksumAlgo::Sha256);
        assert!("crc32".parse::<ChecksumAlgo>().is_err());
    }

    #[test]
    fn validates_digest() {
        assert!(Checksum::new(ChecksumAlgo::Md5, "xyz").is_err());
        let c = Checksum::new(ChecksumAlgo::Md5, "900150983CD24FB0D6963F7D28E17F72").unwrap();
        assert_eq!(c.value, "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn multi_hasher() {
        let mut m = MultiHasher::new([ChecksumAlgo::Sha1, ChecksumAlgo::Sha256]);
        m.update(b"a");
        m.update(b"bc");
        let (sha256, extra, size) = m.finalize();
        assert_eq!(size, 3);
        assert_eq!(sha256, Checksum::of(ChecksumAlgo::Sha256, b"abc"));
        assert_eq!(extra, vec![Checksum::of(ChecksumAlgo::Sha1, b"abc")]);
    }
}
