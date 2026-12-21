//! rpm-md (yum/dnf/zypper repository metadata) support.

pub mod closure;
pub mod compress;
pub mod createrepo;
pub mod dom;
pub mod generate;
pub mod header;
pub mod merge;
pub mod modules;
pub mod primary;
pub mod prune;
pub mod repomd;
pub mod treeinfo;
pub mod vercmp;
mod xml;

pub use repomd::{RepoMd, RepoMdData};

#[derive(Debug, thiserror::Error)]
pub enum RpmError {
    #[error("XML error: {0}")]
    Xml(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid metadata: {0}")]
    Invalid(String),
    #[error(transparent)]
    Checksum(#[from] rr_core::checksum::ChecksumError),
    #[error(transparent)]
    Path(#[from] rr_core::relpath::RelPathError),
}

impl From<quick_xml::Error> for RpmError {
    /// quick-xml's message names only the kind of error; the cause
    /// (position, I/O error) is in its source.
    fn from(e: quick_xml::Error) -> Self {
        match std::error::Error::source(&e) {
            Some(cause) => Self::Xml(format!("{e}: {cause}")),
            None => Self::Xml(e.to_string()),
        }
    }
}

impl From<quick_xml::events::attributes::AttrError> for RpmError {
    fn from(e: quick_xml::events::attributes::AttrError) -> Self {
        Self::Xml(e.to_string())
    }
}

pub type Result<T, E = RpmError> = std::result::Result<T, E>;
