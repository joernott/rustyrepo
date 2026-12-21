//! `Packages` and `Sources` indices.

use rr_core::{Checksum, ChecksumAlgo, RelPath};

use crate::deb822::Paragraph;
use crate::{DebError, Result};

/// A binary package entry from a `Packages` index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryEntry {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub filename: RelPath,
    pub size: u64,
    /// The strongest checksum given.
    pub checksum: Checksum,
    pub source: Option<String>,
}

impl BinaryEntry {
    pub fn from_paragraph(p: &Paragraph) -> Result<Self> {
        let req = |f: &str| p.get(f).ok_or_else(|| DebError::Invalid(format!("Packages stanza without {f}")));
        let name = req("Package")?.to_string();
        let checksum = [
            ("SHA512", ChecksumAlgo::Sha512),
            ("SHA256", ChecksumAlgo::Sha256),
            ("SHA1", ChecksumAlgo::Sha1),
            ("MD5sum", ChecksumAlgo::Md5),
        ]
        .iter()
        .find_map(|(f, a)| p.get(f).map(|v| Checksum::new(*a, v.trim())))
        .ok_or_else(|| DebError::Invalid(format!("package {name}: no checksum")))??;
        Ok(Self {
            version: req("Version")?.to_string(),
            arch: req("Architecture")?.to_string(),
            filename: RelPath::new(req("Filename")?)?,
            size: req("Size")?.trim().parse().map_err(|_| DebError::Invalid(format!("package {name}: bad Size")))?,
            checksum,
            source: p.get("Source").map(|s| s.split_whitespace().next().unwrap_or(s).to_string()),
            name,
        })
    }
}

/// Files of a source package from a `Sources` index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEntry {
    pub name: String,
    pub version: String,
    pub files: Vec<(RelPath, u64, Checksum)>,
}

impl SourceEntry {
    pub fn from_paragraph(p: &Paragraph) -> Result<Self> {
        let name =
            p.get("Package").ok_or_else(|| DebError::Invalid("Sources stanza without Package".into()))?.to_string();
        let dir = p.get("Directory").ok_or_else(|| DebError::Invalid(format!("source {name}: no Directory")))?;
        let (field, algo) = [
            ("Checksums-Sha512", ChecksumAlgo::Sha512),
            ("Checksums-Sha256", ChecksumAlgo::Sha256),
            ("Files", ChecksumAlgo::Md5),
        ]
        .into_iter()
        .find(|(f, _)| p.get(f).is_some())
        .ok_or_else(|| DebError::Invalid(format!("source {name}: no file list")))?;
        let mut files = Vec::new();
        for line in p.lines(field) {
            let mut it = line.split_whitespace();
            let (Some(h), Some(s), Some(f)) = (it.next(), it.next(), it.next()) else {
                return Err(DebError::Invalid(format!("source {name}: bad file line {line:?}")));
            };
            let size = s.parse().map_err(|_| DebError::Invalid(format!("source {name}: bad size")))?;
            files.push((RelPath::new(&format!("{dir}/{f}"))?, size, Checksum::new(algo, h)?));
        }
        Ok(Self { name, version: p.get("Version").unwrap_or_default().to_string(), files })
    }
}

/// Field order of `Packages` stanzas (as apt-ftparchive/dpkg write them).
pub const PACKAGE_FIELD_ORDER: &[&str] = &[
    "Package",
    "Package-Type",
    "Architecture",
    "Subarchitecture",
    "Version",
    "Kernel-Version",
    "Built-Using",
    "Built-For-Profiles",
    "Auto-Built-Package",
    "Multi-Arch",
    "Status",
    "Priority",
    "Class",
    "Essential",
    "Installer-Menu-Item",
    "Section",
    "Source",
    "Origin",
    "Maintainer",
    "Original-Maintainer",
    "Bugs",
    "Config-Version",
    "Conffiles",
    "Triggers-Awaited",
    "Triggers-Pending",
    "Installed-Size",
    "Provides",
    "Pre-Depends",
    "Depends",
    "Recommends",
    "Suggests",
    "Conflicts",
    "Breaks",
    "Replaces",
    "Enhances",
    "Filename",
    "Size",
    "MD5sum",
    "SHA1",
    "SHA256",
    "SHA512",
    "Homepage",
    "Description",
    "Tag",
    "Task",
];

/// Reorders fields: known ones in canonical order, unknown ones after them.
pub fn canonical_order(p: &Paragraph) -> Paragraph {
    let mut fields = Vec::with_capacity(p.fields.len());
    for name in PACKAGE_FIELD_ORDER {
        if let Some(f) = p.fields.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            fields.push(f.clone());
        }
    }
    for f in &p.fields {
        if !PACKAGE_FIELD_ORDER.iter().any(|n| n.eq_ignore_ascii_case(&f.0)) {
            fields.push(f.clone());
        }
    }
    Paragraph { fields }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deb822::parse_all;

    #[test]
    fn entries() {
        let t = "Package: hello\nVersion: 1.0\nArchitecture: all\nFilename: pool/main/h/hello/hello_1.0_all.deb\nSize: 10\nMD5sum: 0123456789abcdef0123456789abcdef\nSHA256: 0000000000000000000000000000000000000000000000000000000000000000\nSource: hello-src (1.0)\n";
        let p = &parse_all(t.as_bytes()).unwrap()[0];
        let e = BinaryEntry::from_paragraph(p).unwrap();
        assert_eq!(e.checksum.algo, ChecksumAlgo::Sha256);
        assert_eq!(e.source.as_deref(), Some("hello-src"));
        let bad = t.replace("pool/main", "../../etc");
        assert!(BinaryEntry::from_paragraph(&parse_all(bad.as_bytes()).unwrap()[0]).is_err());
        let s = "Package: hello\nVersion: 1.0\nDirectory: pool/main/h/hello\nChecksums-Sha256:\n 0000000000000000000000000000000000000000000000000000000000000000 5 hello_1.0.dsc\n";
        let src = SourceEntry::from_paragraph(&parse_all(s.as_bytes()).unwrap()[0]).unwrap();
        assert_eq!(src.files[0].0.as_str(), "pool/main/h/hello/hello_1.0.dsc");
    }
}
