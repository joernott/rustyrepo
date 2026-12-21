//! Encryption of secrets at rest (upstream passwords, private keys, …).
//!
//! A 256-bit master key lives in a file outside the database. Secrets are
//! sealed with ChaCha20-Poly1305 and stored as `rrs1:<base64(nonce|ciphertext)>`.

use std::io::Write;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};

const PREFIX: &str = "rrs1:";
const NONCE_LEN: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("master key file {0}: {1}")]
    Io(String, std::io::Error),
    #[error("master key file {0} is malformed")]
    BadKey(String),
    #[error("random number generator failed")]
    Rng,
    #[error("sealed secret is malformed")]
    Malformed,
    #[error("secret cannot be decrypted (wrong master key?)")]
    Decrypt,
}

#[derive(Clone)]
pub struct MasterKey {
    key: [u8; 32],
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey(..)")
    }
}

impl MasterKey {
    pub fn generate() -> Result<Self, SecretError> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|_| SecretError::Rng)?;
        Ok(Self { key })
    }

    /// Loads the key, or creates it with mode 0600 when the file does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self, SecretError> {
        if path.exists() {
            return Self::load(path);
        }
        let key = Self::generate()?;
        let io = |e| SecretError::Io(path.display().to_string(), e);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let mut f = open_private(path).map_err(io)?;
        writeln!(f, "{}", B64.encode(key.key)).map_err(io)?;
        f.sync_all().map_err(io)?;
        Ok(key)
    }

    pub fn load(path: &Path) -> Result<Self, SecretError> {
        let name = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|e| SecretError::Io(name.clone(), e))?;
        let bytes = B64.decode(text.trim()).map_err(|_| SecretError::BadKey(name.clone()))?;
        let key: [u8; 32] = bytes.try_into().map_err(|_| SecretError::BadKey(name))?;
        Ok(Self { key })
    }

    /// Whether `text` is this key's file content. Credential files of
    /// remotes must not be the master key: it would be sent upstream.
    pub fn is_key_text(&self, text: &str) -> bool {
        B64.decode(text.trim()).is_ok_and(|b| b.as_slice() == self.key.as_slice())
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(&Key::from(self.key))
    }

    pub fn seal(&self, plaintext: &[u8]) -> Result<String, SecretError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| SecretError::Rng)?;
        let ct = self.cipher().encrypt(&Nonce::from(nonce), plaintext).map_err(|_| SecretError::Decrypt)?;
        let mut out = nonce.to_vec();
        out.extend_from_slice(&ct);
        Ok(format!("{PREFIX}{}", B64.encode(out)))
    }

    pub fn open(&self, sealed: &str) -> Result<Vec<u8>, SecretError> {
        let b = sealed.strip_prefix(PREFIX).ok_or(SecretError::Malformed)?;
        let raw = B64.decode(b).map_err(|_| SecretError::Malformed)?;
        if raw.len() < NONCE_LEN + 16 {
            return Err(SecretError::Malformed);
        }
        let (nonce, ct) = raw.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| SecretError::Malformed)?;
        self.cipher().decrypt(&Nonce::from(nonce), ct).map_err(|_| SecretError::Decrypt)
    }

    pub fn open_string(&self, sealed: &str) -> Result<String, SecretError> {
        String::from_utf8(self.open(sealed)?).map_err(|_| SecretError::Malformed)
    }

    pub fn is_sealed(s: &str) -> bool {
        s.starts_with(PREFIX)
    }
}

/// Creates a new file readable only by the owner.
pub fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_tamper() {
        let k = MasterKey::generate().unwrap();
        let s = k.seal(b"hunter2").unwrap();
        assert!(MasterKey::is_sealed(&s));
        assert_eq!(k.open_string(&s).unwrap(), "hunter2");
        let other = MasterKey::generate().unwrap();
        assert!(matches!(other.open(&s), Err(SecretError::Decrypt)));
        assert!(k.open("rrs1:AAAA").is_err());
    }

    #[test]
    fn file_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/master.key");
        let a = MasterKey::load_or_create(&p).unwrap();
        let b = MasterKey::load_or_create(&p).unwrap();
        assert_eq!(a.key, b.key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
