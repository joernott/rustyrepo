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

/// Most bytes [`limited_decoder`] lets through for a compressed file of
/// `compressed` bytes: the uncompressed size the metadata declares (plus
/// 1 MiB), else 200 times the compressed size but at least 256 MiB.
pub fn output_limit(compressed: u64, declared: Option<u64>) -> u64 {
    match declared {
        Some(d) => d.saturating_add(1 << 20),
        None => compressed.saturating_mul(200).max(256 << 20),
    }
}

/// Like [`decoder`], but fails once the output exceeds `limit` bytes, so
/// that a decompression bomb from a hostile upstream cannot exhaust memory
/// or disk.
pub fn limited_decoder<'a, R: Read + 'a>(r: R, c: Compression, limit: u64) -> std::io::Result<Box<dyn BufRead + 'a>> {
    struct Limited<R> {
        inner: R,
        read: u64,
        limit: u64,
    }
    impl<R: Read> Read for Limited<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.read += n as u64;
            if self.read > self.limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("decompressed data is larger than {} bytes", self.limit),
                ));
            }
            Ok(n)
        }
    }
    let inner = decoder(r, c)?;
    Ok(Box::new(BufReader::with_capacity(64 * 1024, Limited { inner, read: 0, limit })))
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

/// Writer that hashes (SHA-256) and counts what passes through it.
pub struct HashWriter<W: Write> {
    pub inner: W,
    hasher: rr_core::Hasher,
    size: u64,
}

impl<W: Write> HashWriter<W> {
    pub fn new(inner: W) -> Self {
        Self { inner, hasher: rr_core::Hasher::new(rr_core::ChecksumAlgo::Sha256), size: 0 }
    }

    pub fn finish(self) -> (W, rr_core::Checksum, u64) {
        (self.inner, self.hasher.finalize(), self.size)
    }
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// A streaming compressor. Call [`Encoder::finish`] to flush the trailer.
pub enum Encoder<W: Write> {
    None(W),
    Gz(flate2::write::GzEncoder<W>),
    Xz(liblzma::write::XzEncoder<W>),
    Zstd(zstd::stream::write::Encoder<'static, W>),
    Bz2(bzip2::write::BzEncoder<W>),
}

impl<W: Write> Encoder<W> {
    pub fn new(w: W, c: Compression) -> std::io::Result<Self> {
        Ok(match c {
            Compression::None => Self::None(w),
            Compression::Gz => Self::Gz(flate2::GzBuilder::new().mtime(0).write(w, flate2::Compression::default())),
            Compression::Xz => Self::Xz(liblzma::write::XzEncoder::new(w, 6)),
            Compression::Zstd => Self::Zstd(zstd::stream::write::Encoder::new(w, 3)?),
            Compression::Bz2 => Self::Bz2(bzip2::write::BzEncoder::new(w, bzip2::Compression::best())),
            Compression::Zck => {
                return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "zchunk output"));
            }
        })
    }

    pub fn finish(self) -> std::io::Result<W> {
        match self {
            Self::None(w) => Ok(w),
            Self::Gz(e) => e.finish(),
            Self::Xz(e) => e.finish(),
            Self::Zstd(e) => e.finish(),
            Self::Bz2(e) => e.finish(),
        }
    }
}

impl<W: Write> Write for Encoder<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::None(w) => w.write(buf),
            Self::Gz(e) => e.write(buf),
            Self::Xz(e) => e.write(buf),
            Self::Zstd(e) => e.write(buf),
            Self::Bz2(e) => e.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::None(w) => w.flush(),
            Self::Gz(e) => e.flush(),
            Self::Xz(e) => e.flush(),
            Self::Zstd(e) => e.flush(),
            Self::Bz2(e) => e.flush(),
        }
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
        // A small bomb: 8 MiB of zeros compress to a few KiB.
        let bomb = compress(&vec![0u8; 8 << 20], Compression::Gz).unwrap();
        let mut out = Vec::new();
        let e = limited_decoder(&bomb[..], Compression::Gz, 1 << 20).unwrap().read_to_end(&mut out).unwrap_err();
        assert!(e.to_string().contains("larger than"), "{e}");
        out.clear();
        limited_decoder(&bomb[..], Compression::Gz, 8 << 20).unwrap().read_to_end(&mut out).unwrap();
        assert_eq!(out.len(), 8 << 20);
        assert_eq!(output_limit(1000, Some(5000)), 5000 + (1 << 20));
        assert_eq!(output_limit(10 << 20, None), 2000 << 20);
        assert_eq!(output_limit(10, None), 256 << 20);
        for c in [Compression::None, Compression::Gz, Compression::Xz, Compression::Zstd, Compression::Bz2] {
            let mut e = Encoder::new(Vec::new(), c).unwrap();
            e.write_all(&data).unwrap();
            assert_eq!(decompress(&e.finish().unwrap(), c).unwrap(), data, "{c:?}");
        }
    }
}
