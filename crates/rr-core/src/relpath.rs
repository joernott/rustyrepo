//! Validated relative paths inside a repository tree.
//!
//! Every path that comes from upstream metadata (`location href`, `Filename:`)
//! or from rsync passes through [`RelPath::new`] before it touches the file
//! system, so hostile metadata cannot escape the tree (`../../etc/passwd`).

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RelPath(String);

#[derive(Debug, thiserror::Error)]
#[error("unsafe or invalid relative path {path:?}: {reason}")]
pub struct RelPathError {
    pub path: String,
    pub reason: &'static str,
}

impl RelPath {
    /// Normalises `./` and duplicate slashes, and rejects absolute paths,
    /// `..` components, empty paths and NUL bytes.
    pub fn new(path: &str) -> Result<Self, RelPathError> {
        let err = |reason| RelPathError { path: path.to_string(), reason };
        if path.contains('\0') {
            return Err(err("contains NUL"));
        }
        if path.starts_with('/') {
            return Err(err("absolute path"));
        }
        let mut parts = Vec::new();
        for comp in path.split('/') {
            match comp {
                "" | "." => continue,
                ".." => return Err(err("contains '..'")),
                c => parts.push(c),
            }
        }
        if parts.is_empty() {
            return Err(err("empty path"));
        }
        Ok(Self(parts.join("/")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Joins this path below `base`. Safe because of the validation in `new`.
    pub fn under(&self, base: &Path) -> PathBuf {
        base.join(&self.0)
    }

    /// Joins a further relative path.
    pub fn join(&self, other: &str) -> Result<Self, RelPathError> {
        Self::new(&format!("{}/{}", self.0, other))
    }

    pub fn file_name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }

    pub fn parent(&self) -> Option<&str> {
        self.0.rsplit_once('/').map(|(p, _)| p)
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for RelPath {
    type Error = RelPathError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::new(&s)
    }
}

impl From<RelPath> for String {
    fn from(p: RelPath) -> Self {
        p.0
    }
}

impl AsRef<str> for RelPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises() {
        assert_eq!(RelPath::new("./a//b/./c.rpm").unwrap().as_str(), "a/b/c.rpm");
        assert_eq!(RelPath::new("Packages/x.rpm").unwrap().file_name(), "x.rpm");
        assert_eq!(RelPath::new("Packages/x.rpm").unwrap().parent(), Some("Packages"));
    }

    #[test]
    fn rejects_unsafe() {
        for p in ["/etc/passwd", "../x", "a/../../x", "", ".", "a/\0b"] {
            assert!(RelPath::new(p).is_err(), "{p:?} must be rejected");
        }
    }
}
