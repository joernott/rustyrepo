//! `.treeinfo` of installer trees (kickstart/PXE). Only the `[checksums]`
//! section matters for mirroring: it lists installer images with checksums.

use rr_core::{Checksum, RelPath};

use crate::{Result, RpmError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeFile {
    pub path: RelPath,
    pub checksum: Checksum,
}

/// Parses the `[checksums]` section: `images/pxeboot/vmlinuz = sha256:abcd…`.
pub fn parse_checksums(text: &str) -> Result<Vec<TreeFile>> {
    let mut out = Vec::new();
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            in_section = line == "[checksums]";
            continue;
        }
        if !in_section {
            continue;
        }
        let (path, sum) =
            line.split_once('=').ok_or_else(|| RpmError::Invalid(format!("treeinfo: bad line {line:?}")))?;
        let (algo, value) =
            sum.trim().split_once(':').ok_or_else(|| RpmError::Invalid(format!("treeinfo: bad checksum {sum:?}")))?;
        out.push(TreeFile { path: RelPath::new(path.trim())?, checksum: Checksum::new(algo.parse()?, value)? });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let t = "[general]\nname = Rocky\n[checksums]\nimages/install.img = sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\n\n[images-x86_64]\nkernel = images/pxeboot/vmlinuz\n";
        let f = parse_checksums(t).unwrap();
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].path.as_str(), "images/install.img");
        assert!(parse_checksums("[checksums]\n../x = sha256:00").is_err());
    }
}
