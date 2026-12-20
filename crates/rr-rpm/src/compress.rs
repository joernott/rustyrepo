//! Compression formats used for repository metadata.

use std::io::{BufRead, BufReader, Read, Write};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    None,
    Gz,
    Xz,
    Zstd,
    Bz2,
    /// zchunk: mirrored verbatim, never parsed.
    Zck,
}

impl Compression {
    /// Detects the format from a file name.
    pub fn from_path(path: &str) -> Self {
        let p = path.to_ascii_lowercase();
        if p.ends_with(".gz") {
            Self::Gz
        } else if p.ends_with(".xz") {
            Self::Xz
        } else if p.ends_with(".zst") || p.ends_with(".zstd") {
            Self::Zstd
        } else if p.ends_with(".bz2") {
            Self::Bz2
        } else if p.ends_with(".zck") {
            Self::Zck
        } else {
            Self::None
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Gz => ".gz",
            Self::Xz => ".xz",
            Self::Zstd => ".zst",
            Self::Bz2 => ".bz2",
            Self::Zck => ".zck",
        }
    }
}

/// Wraps a reader with the matching decompressor.
pub fn decoder<'a, R: Read + 'a>(r: R, c: Compression) -> std::io::Result<Box<dyn BufRead + 'a>> {
    const BUF: usize = 256 * 1024;
    Ok(match c {
        Compression::None => Box::new(BufReader::with_capacity(BUF, r)),
        Compression::Gz => Box::new(BufReader::with_capacity(BUF, flate2::read::MultiGzDecoder::new(r))),
        Compression::Xz => Box::new(BufReader::with_capacity(BUF, liblzma::read::XzDecoder::new_multi_decoder(r))),
        Compression::Zstd => Box::new(BufReader::with_capacity(BUF, zstd::stream::read::Decoder::new(r)?)),
        Compression::Bz2 => Box::new(BufReader::with_capacity(BUF, bzip2::read::MultiBzDecoder::new(r))),
        Compression::Zck => {
            return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "zchunk metadata cannot be parsed"));
        }
    })
}

/// Decompresses a whole buffer.
pub fn decompress(data: &[u8], c: Compression) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    decoder(data, c)?.read_to_end(&mut out)?;
    Ok(out)
}

/// Compresses a whole buffer. Output is deterministic (no timestamps).
pub fn compress(data: &[u8], c: Compression) -> std::io::Result<Vec<u8>> {
    match c {
        Compression::None => Ok(data.to_vec()),
        Compression::Gz => {
            let mut e = flate2::GzBuilder::new().mtime(0).write(Vec::new(), flate2::Compression::default());
            e.write_all(data)?;
            e.finish()
        }
        Compression::Xz => {
            let mut e = liblzma::write::XzEncoder::new(Vec::new(), 6);
            e.write_all(data)?;
            e.finish()
        }
        Compression::Zstd => zstd::stream::encode_all(data, 10),
        Compression::Bz2 => {
            let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::best());
            e.write_all(data)?;
            e.finish()
        }
        Compression::Zck => Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "zchunk output")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all() {
        let data = b"<metadata>hello hello hello</metadata>".repeat(100);
        for c in [Compression::None, Compression::Gz, Compression::Xz, Compression::Zstd, Compression::Bz2] {
            let z = compress(&data, c).unwrap();
            assert_eq!(decompress(&z, c).unwrap(), data, "{c:?}");
            assert_eq!(compress(&data, c).unwrap(), z, "{c:?} must be deterministic");
        }
        assert_eq!(Compression::from_path("repodata/x-primary.xml.zst"), Compression::Zstd);
        assert_eq!(Compression::from_path("repodata/x-primary.sqlite.bz2"), Compression::Bz2);
        assert!(decoder(&b""[..], Compression::Zck).is_err());
    }
}
