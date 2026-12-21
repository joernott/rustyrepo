//! OpenPGP support (rPGP): verifying upstream metadata signatures and
//! signing published metadata.

pub mod sign;
pub mod verify;

pub use sign::{KeyAlgo, KeyMaterial, Signer};
pub use verify::{Keyring, Verified};

#[derive(Debug, thiserror::Error)]
pub enum PgpError {
    #[error("OpenPGP error: {0}")]
    Pgp(#[from] pgp::errors::Error),
    #[error("cannot read key file {path}: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("no usable OpenPGP keys found in {0}")]
    NoKeys(String),
    #[error("no signature found")]
    NoSignature,
    #[error("signature verification failed: {0}")]
    BadSignature(String),
    #[error("signing key: {0}")]
    Key(String),
    #[error("{0}")]
    Passphrase(String),
}

pub type Result<T, E = PgpError> = std::result::Result<T, E>;
