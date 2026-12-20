//! Verification of detached signatures (`repomd.xml.asc`, `Release.gpg`).

use std::io::Cursor;
use std::path::Path;

use pgp::composed::{Deserializable, DetachedSignature, SignedPublicKey};
use pgp::types::KeyDetails;

use crate::{PgpError, Result};

/// A set of trusted public keys.
#[derive(Debug, Clone, Default)]
pub struct Keyring {
    keys: Vec<SignedPublicKey>,
}

/// Which key produced a valid signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// Fingerprint of the primary key (uppercase hex).
    pub primary_fingerprint: String,
    /// Fingerprint of the (sub)key that made the signature.
    pub signer_fingerprint: String,
}

fn is_armored(data: &[u8]) -> bool {
    let start = data.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(0);
    data[start..].starts_with(b"-----BEGIN PGP")
}

impl Keyring {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses armored (one or more blocks) or binary keys/keyrings.
    pub fn add_bytes(&mut self, data: &[u8], origin: &str) -> Result<usize> {
        let mut added = 0;
        let iter: Box<dyn Iterator<Item = pgp::errors::Result<SignedPublicKey>>> = if is_armored(data) {
            Box::new(SignedPublicKey::from_armor_many(Cursor::new(data.to_vec()))?.0)
        } else {
            Box::new(SignedPublicKey::from_bytes_many(Cursor::new(data.to_vec()))?)
        };
        for key in iter {
            let key = key?;
            // Only keys whose self-signatures and subkey bindings are valid.
            if key.verify_bindings().is_ok() {
                self.keys.push(key);
                added += 1;
            }
        }
        if added == 0 {
            return Err(PgpError::NoKeys(origin.to_string()));
        }
        Ok(added)
    }

    pub fn add_file(&mut self, path: &Path) -> Result<usize> {
        let data = std::fs::read(path).map_err(|source| PgpError::Io { path: path.display().to_string(), source })?;
        self.add_bytes(&data, &path.display().to_string())
    }

    pub fn from_files<P: AsRef<Path>>(paths: &[P]) -> Result<Self> {
        let mut k = Self::new();
        for p in paths {
            k.add_file(p.as_ref())?;
        }
        Ok(k)
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn fingerprints(&self) -> Vec<String> {
        self.keys.iter().map(|k| fpr(&k.primary_key.fingerprint())).collect()
    }

    /// Verifies a detached signature (armored or binary; may contain several
    /// signatures). Succeeds if any signature was made by any trusted key
    /// (primary or bound subkey).
    pub fn verify_detached(&self, data: &[u8], signature: &[u8]) -> Result<Verified> {
        let sigs: Vec<DetachedSignature> = if is_armored(signature) {
            DetachedSignature::from_armor_many(Cursor::new(signature.to_vec()))?.0.collect::<Result<_, _>>()?
        } else {
            DetachedSignature::from_bytes_many(Cursor::new(signature.to_vec()))?.collect::<Result<_, _>>()?
        };
        if sigs.is_empty() {
            return Err(PgpError::NoSignature);
        }
        let mut last_err = String::from("no trusted key matches the signature");
        for sig in &sigs {
            for key in &self.keys {
                match sig.verify(&key.primary_key, data) {
                    Ok(()) => {
                        let f = fpr(&key.primary_key.fingerprint());
                        return Ok(Verified { primary_fingerprint: f.clone(), signer_fingerprint: f });
                    }
                    Err(e) => last_err = e.to_string(),
                }
                for sub in &key.public_subkeys {
                    if sig.verify(&sub.key, data).is_ok() {
                        return Ok(Verified {
                            primary_fingerprint: fpr(&key.primary_key.fingerprint()),
                            signer_fingerprint: fpr(&sub.key.fingerprint()),
                        });
                    }
                }
            }
        }
        Err(PgpError::BadSignature(last_err))
    }
}

impl Keyring {
    /// Verifies a signature over canonical text (clearsigned messages).
    pub fn verify_text(&self, text: &str, signature: &[u8]) -> Result<Verified> {
        let (sig, _) = DetachedSignature::from_armor_single(Cursor::new(signature.to_vec()))?;
        for key in &self.keys {
            if sig.verify(&key.primary_key, text.as_bytes()).is_ok() {
                let f = fpr(&key.primary_key.fingerprint());
                return Ok(Verified { primary_fingerprint: f.clone(), signer_fingerprint: f });
            }
            for sub in &key.public_subkeys {
                if sig.verify(&sub.key, text.as_bytes()).is_ok() {
                    return Ok(Verified {
                        primary_fingerprint: fpr(&key.primary_key.fingerprint()),
                        signer_fingerprint: fpr(&sub.key.fingerprint()),
                    });
                }
            }
        }
        Err(PgpError::BadSignature("no trusted key matches".into()))
    }
}

pub(crate) fn fpr(f: &pgp::types::Fingerprint) -> String {
    format!("{f:X}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(p: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(p)
    }

    #[test]
    fn verifies_fixture_repomd() {
        let k = Keyring::from_files(&[fixture("keys/test-key.pub.asc")]).unwrap();
        assert_eq!(k.len(), 1);
        let data = std::fs::read(fixture("rpm/v1/repodata/repomd.xml")).unwrap();
        let sig = std::fs::read(fixture("rpm/v1/repodata/repomd.xml.asc")).unwrap();
        let v = k.verify_detached(&data, &sig).unwrap();
        assert_eq!(v.primary_fingerprint, k.fingerprints()[0]);
        assert_eq!(v.primary_fingerprint.len(), 40);

        let mut tampered = data.clone();
        tampered[10] ^= 1;
        assert!(matches!(k.verify_detached(&tampered, &sig), Err(PgpError::BadSignature(_))));
        // v2's signature does not match v1's data.
        let sig2 = std::fs::read(fixture("rpm/v2/repodata/repomd.xml.asc")).unwrap();
        assert!(k.verify_detached(&data, &sig2).is_err());
    }

    #[test]
    fn rejects_garbage() {
        let mut k = Keyring::new();
        assert!(k.add_bytes(b"not a key", "x").is_err());
        let k = Keyring::from_files(&[fixture("keys/test-key.pub.asc")]).unwrap();
        assert!(k.verify_detached(b"x", b"garbage").is_err());
    }
}
