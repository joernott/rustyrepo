//! APT repository formats: deb822 control files, `Release`, `Packages`,
//! `Sources`, `.deb` archives and Debian version comparison.

pub mod closure;
pub mod deb822;
pub mod debfile;
pub mod packages;
pub mod release;
pub mod version;

#[derive(Debug, thiserror::Error)]
pub enum DebError {
    #[error("invalid data: {0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Path(#[from] rr_core::relpath::RelPathError),
    #[error(transparent)]
    Checksum(#[from] rr_core::checksum::ChecksumError),
}

pub type Result<T, E = DebError> = std::result::Result<T, E>;
