//! Signing keys and signatures for published metadata.

use std::io::{Cursor, Write};
use std::process::{Command, Stdio};

use pgp::composed::{
    ArmorOptions, CleartextSignedMessage, Deserializable, DetachedSignature, EncryptionCaps, KeyType,
    SecretKeyParamsBuilder, SignedPublicKey, SignedSecretKey,
};
use pgp::crypto::hash::HashAlgorithm;
use pgp::types::{KeyDetails, Password};

use crate::verify::fpr;
use crate::{PgpError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAlgo {
    /// RSA 4096: accepted by every client (EL7+, Debian, SUSE).
    Rsa4096,
    /// Ed25519: small and fast; needs current clients.
    Ed25519,
}

impl std::str::FromStr for KeyAlgo {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, String> {
        match s {
            "rsa4096" | "rsa" => Ok(Self::Rsa4096),
            "ed25519" => Ok(Self::Ed25519),
            _ => Err(format!("unknown key algorithm {s:?} (rsa4096, ed25519)")),
        }
    }
}

/// A generated or imported key, armored.
#[derive(Clone)]
pub struct KeyMaterial {
    pub fingerprint: String,
    pub public_armored: String,
    pub secret_armored: String,
}

impl std::fmt::Debug for KeyMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyMaterial").field("fingerprint", &self.fingerprint).finish_non_exhaustive()
    }
}

fn armor_public(k: &SignedPublicKey) -> Result<String> {
    Ok(k.to_armored_string(ArmorOptions::default())?)
}

/// Generates a signing-only key without passphrase (it is sealed with the
/// master key at rest).
pub fn generate(user_id: &str, algo: KeyAlgo) -> Result<KeyMaterial> {
    let key_type = match algo {
        KeyAlgo::Rsa4096 => KeyType::Rsa(4096),
        KeyAlgo::Ed25519 => KeyType::Ed25519Legacy,
    };
    let mut params = SecretKeyParamsBuilder::default();
    params
        .key_type(key_type)
        .can_certify(true)
        .can_sign(true)
        .can_encrypt(EncryptionCaps::None)
        .primary_user_id(user_id.into());
    let params = params.build().map_err(|e| PgpError::BadSignature(format!("key parameters: {e}")))?;
    let secret = params.generate(&mut rand::rng())?;
    material(&secret)
}

fn material(secret: &SignedSecretKey) -> Result<KeyMaterial> {
    let public = SignedPublicKey::from(secret.clone());
    Ok(KeyMaterial {
        fingerprint: fpr(&secret.primary_key.fingerprint()),
        public_armored: armor_public(&public)?,
        secret_armored: secret.to_armored_string(ArmorOptions::default())?,
    })
}

/// Imports an armored secret key. Passphrase-protected keys are rejected.
pub fn import_secret(armored: &str) -> Result<KeyMaterial> {
    let (secret, _) = SignedSecretKey::from_armor_single(Cursor::new(armored.as_bytes().to_vec()))?;
    secret.verify_bindings()?;
    let s = Signer::Local(Box::new(secret.clone()));
    s.sign_detached(b"probe").map_err(|_| {
        PgpError::BadSignature("cannot sign with this key (passphrase protected? remove the passphrase first)".into())
    })?;
    material(&secret)
}

/// Fingerprint and armored form of a public key (for external signers).
pub fn public_info(armored: &str) -> Result<(String, String)> {
    let (k, _) = SignedPublicKey::from_armor_single(Cursor::new(armored.as_bytes().to_vec()))?;
    Ok((fpr(&k.primary_key.fingerprint()), armor_public(&k)?))
}

/// Something that produces signatures.
pub enum Signer {
    Local(Box<SignedSecretKey>),
    /// External command, e.g. `gpg --batch --local-user ABCD --armor`.
    /// For detached signatures `--detach-sign` is appended, for clearsigned
    /// text `--clearsign`. Data goes to stdin, the signature comes from stdout.
    External(String),
}

impl std::fmt::Debug for Signer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(k) => write!(f, "Signer::Local({})", fpr(&k.primary_key.fingerprint())),
            Self::External(c) => write!(f, "Signer::External({c})"),
        }
    }
}

impl Signer {
    pub fn from_secret_armored(armored: &str) -> Result<Self> {
        let (secret, _) = SignedSecretKey::from_armor_single(Cursor::new(armored.as_bytes().to_vec()))?;
        Ok(Self::Local(Box::new(secret)))
    }

    /// ASCII-armored detached signature (`repomd.xml.asc`, `Release.gpg`).
    pub fn sign_detached(&self, data: &[u8]) -> Result<String> {
        match self {
            Self::Local(k) => {
                let sig = DetachedSignature::sign_binary_data(
                    &mut rand::rng(),
                    &k.primary_key,
                    &Password::empty(),
                    HashAlgorithm::Sha256,
                    data,
                )?;
                Ok(sig.to_armored_string(ArmorOptions::default())?)
            }
            Self::External(cmd) => run_external(cmd, "--detach-sign", data),
        }
    }

    /// Clearsigned text (`InRelease`).
    pub fn clearsign(&self, text: &str) -> Result<String> {
        match self {
            Self::Local(k) => {
                let msg = CleartextSignedMessage::sign(&mut rand::rng(), text, &k.primary_key, &Password::empty())?;
                Ok(msg.to_armored_string(ArmorOptions::default())?)
            }
            Self::External(cmd) => run_external(cmd, "--clearsign", text.as_bytes()),
        }
    }
}

fn run_external(cmd: &str, mode: &str, data: &[u8]) -> Result<String> {
    let mut parts = cmd.split_whitespace();
    let prog = parts.next().ok_or_else(|| PgpError::BadSignature("empty signing command".into()))?;
    let mut child = Command::new(prog)
        .args(parts)
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| PgpError::Io { path: prog.to_string(), source: e })?;
    child.stdin.take().expect("piped").write_all(data).map_err(|e| PgpError::Io { path: prog.into(), source: e })?;
    let out = child.wait_with_output().map_err(|e| PgpError::Io { path: prog.into(), source: e })?;
    if !out.status.success() {
        return Err(PgpError::BadSignature(format!(
            "signing command failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    String::from_utf8(out.stdout).map_err(|_| PgpError::BadSignature("signing command output is not text".into()))
}

/// Verifies a clearsigned message and returns the signed text.
pub fn verify_clearsigned(keyring: &crate::Keyring, armored: &str) -> Result<(String, crate::Verified)> {
    let (msg, _) = CleartextSignedMessage::from_string(armored)?;
    let text = msg.signed_text();
    for sig in msg.signatures() {
        let detached = DetachedSignature::new(sig.clone());
        let bytes = detached.to_armored_string(ArmorOptions::default())?;
        if let Ok(v) = keyring.verify_text(&text, bytes.as_bytes()) {
            return Ok((text.replace("\r\n", "\n"), v));
        }
    }
    Err(PgpError::BadSignature("no valid signature from a trusted key".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Keyring;

    #[test]
    fn generate_sign_verify_ed25519() {
        let k = generate("Rustyrepo Test <rr@example.invalid>", KeyAlgo::Ed25519).unwrap();
        let mut ring = Keyring::new();
        ring.add_bytes(k.public_armored.as_bytes(), "gen").unwrap();
        let signer = Signer::from_secret_armored(&k.secret_armored).unwrap();
        let sig = signer.sign_detached(b"repomd").unwrap();
        assert!(sig.starts_with("-----BEGIN PGP SIGNATURE-----"));
        assert_eq!(ring.verify_detached(b"repomd", sig.as_bytes()).unwrap().primary_fingerprint, k.fingerprint);
        assert!(ring.verify_detached(b"other", sig.as_bytes()).is_err());

        let text = "Origin: test\nSuite: stable\n-dash line\n";
        let signed = signer.clearsign(text).unwrap();
        assert!(signed.starts_with("-----BEGIN PGP SIGNED MESSAGE-----"));
        let (back, v) = verify_clearsigned(&ring, &signed).unwrap();
        assert_eq!(back, text);
        assert_eq!(v.primary_fingerprint, k.fingerprint);

        let again = import_secret(&k.secret_armored).unwrap();
        assert_eq!(again.fingerprint, k.fingerprint);
        assert_eq!(public_info(&k.public_armored).unwrap().0, k.fingerprint);
    }

    #[test]
    fn imports_fixture_key_and_gpg_accepts_signature() {
        let sec = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/keys/test-key.sec.asc"),
        )
        .unwrap();
        let k = import_secret(&sec).unwrap();
        let signer = Signer::from_secret_armored(&k.secret_armored).unwrap();
        let sig = signer.sign_detached(b"hello").unwrap();
        // Cross-check with GnuPG when available.
        if Command::new("gpg").arg("--version").output().is_ok() {
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("data"), b"hello").unwrap();
            std::fs::write(d.path().join("data.asc"), &sig).unwrap();
            std::fs::write(d.path().join("key.asc"), &k.public_armored).unwrap();
            let home = d.path().join("gnupg");
            std::fs::create_dir(&home).unwrap();
            let gpg = |args: &[&str]| {
                Command::new("gpg").arg("--homedir").arg(&home).arg("--batch").args(args).output().unwrap()
            };
            assert!(gpg(&["--import", d.path().join("key.asc").to_str().unwrap()]).status.success());
            let out = gpg(&[
                "--verify",
                d.path().join("data.asc").to_str().unwrap(),
                d.path().join("data").to_str().unwrap(),
            ]);
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }
}
