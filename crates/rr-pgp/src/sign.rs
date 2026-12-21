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

/// Whether the primary key may sign data. Keys without key flags (old
/// keys) may.
fn primary_signs(k: &SignedSecretKey) -> bool {
    let mut flags = k
        .details
        .direct_signatures
        .iter()
        .chain(k.details.users.iter().flat_map(|u| u.signatures.iter()))
        .map(|s| s.key_flags())
        .filter(|f| f.certify() || f.sign() || f.encrypt_comms() || f.encrypt_storage() || f.authentication())
        .map(|f| f.sign())
        .peekable();
    flags.peek().is_none() || flags.any(|signs| signs)
}

/// The signing subkey, if the key has one: keys made with `gpg` often keep
/// the primary key for certification only.
fn signing_subkey(k: &SignedSecretKey) -> Option<&pgp::packet::SecretSubkey> {
    k.secret_subkeys.iter().rev().find(|s| s.signatures.iter().any(|sig| sig.key_flags().sign())).map(|s| &s.key)
}

/// Imports an existing secret key (armored or binary). A key protected by a
/// passphrase needs it; the stored copy has none (it is sealed with the
/// master key at rest). Signatures are made with the signing subkey if the
/// primary key is not allowed to sign.
pub fn import_secret(data: &[u8], passphrase: Option<&str>) -> Result<KeyMaterial> {
    let (mut secret, _) = SignedSecretKey::from_reader_single(Cursor::new(data.to_vec()))
        .map_err(|e| PgpError::Key(format!("not an OpenPGP secret key: {e}")))?;
    secret.verify_bindings().map_err(|e| PgpError::Key(format!("invalid self-signatures: {e}")))?;
    let locked = secret.primary_key.secret_params().is_encrypted()
        || secret.secret_subkeys.iter().any(|s| s.key.secret_params().is_encrypted());
    if locked {
        let pw = match passphrase {
            Some(p) if !p.is_empty() => Password::from(p),
            _ => return Err(PgpError::Passphrase("the key is protected by a passphrase; give it".into())),
        };
        let wrong = |_| PgpError::Passphrase("the passphrase does not unlock the key".into());
        // The packets are built anew: the unlocked material has another
        // length than the header read from the file says.
        if secret.primary_key.secret_params().is_encrypted() {
            let mut k = secret.primary_key.clone();
            k.remove_password(&pw).map_err(wrong)?;
            secret.primary_key = pgp::packet::SecretKey::new(k.public_key().clone(), k.secret_params().clone())?;
        }
        for sub in &mut secret.secret_subkeys {
            if sub.key.secret_params().is_encrypted() {
                let mut k = sub.key.clone();
                k.remove_password(&pw).map_err(wrong)?;
                sub.key = pgp::packet::SecretSubkey::new(k.public_key().clone(), k.secret_params().clone())?;
            }
        }
    }
    if !primary_signs(&secret) && signing_subkey(&secret).is_none() {
        return Err(PgpError::Key("the key has no part that may sign (no signing capability)".into()));
    }
    // Sign and verify once, so that a key we cannot use fails here and not
    // at the first publish.
    let signer = Signer::Local(Box::new(secret.clone()));
    let sig =
        signer.sign_detached(b"rustyrepo import probe").map_err(|e| PgpError::Key(format!("cannot sign: {e}")))?;
    let m = material(&secret)?;
    let mut ring = crate::Keyring::new();
    ring.add_bytes(m.public_armored.as_bytes(), "imported key")?;
    ring.verify_detached(b"rustyrepo import probe", sig.as_bytes())
        .map_err(|e| PgpError::Key(format!("the key's own signature does not verify: {e}")))?;
    Ok(m)
}

/// Fingerprint of a secret key file, without unlocking it.
pub fn secret_fingerprint(data: &[u8]) -> Result<String> {
    let (secret, _) = SignedSecretKey::from_reader_single(Cursor::new(data.to_vec()))
        .map_err(|e| PgpError::Key(format!("not an OpenPGP secret key: {e}")))?;
    Ok(fpr(&secret.primary_key.fingerprint()))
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
                let (rng, pw, hash) = (&mut rand::rng(), Password::empty(), HashAlgorithm::Sha256);
                let sig = match signing_subkey(k) {
                    Some(sub) if !primary_signs(k) => DetachedSignature::sign_binary_data(rng, sub, &pw, hash, data)?,
                    _ => DetachedSignature::sign_binary_data(rng, &k.primary_key, &pw, hash, data)?,
                };
                Ok(sig.to_armored_string(ArmorOptions::default())?)
            }
            Self::External(cmd) => run_external(cmd, "--detach-sign", data),
        }
    }

    /// Clearsigned text (`InRelease`).
    pub fn clearsign(&self, text: &str) -> Result<String> {
        match self {
            Self::Local(k) => {
                let (rng, pw) = (&mut rand::rng(), Password::empty());
                let msg = match signing_subkey(k) {
                    Some(sub) if !primary_signs(k) => CleartextSignedMessage::sign(rng, text, sub, &pw)?,
                    _ => CleartextSignedMessage::sign(rng, text, &k.primary_key, &pw)?,
                };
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

        let again = import_secret(k.secret_armored.as_bytes(), None).unwrap();
        assert_eq!(again.fingerprint, k.fingerprint);
        assert_eq!(public_info(&k.public_armored).unwrap().0, k.fingerprint);
    }

    #[test]
    fn imports_fixture_key_and_gpg_accepts_signature() {
        let sec = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/keys/test-key.sec.asc"),
        )
        .unwrap();
        let k = import_secret(sec.as_bytes(), None).unwrap();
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

    /// A key as `gpg` makes it by default for careful users: the primary key
    /// only certifies, a subkey signs, everything is passphrase-protected.
    #[test]
    fn imports_protected_key_and_signs_with_the_subkey() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/keys");
        let armored = std::fs::read(dir.join("subkey-protected.sec.asc")).unwrap();
        let binary = std::fs::read(dir.join("subkey-protected.sec.gpg")).unwrap();
        const PRIMARY: &str = "A594F6943F7D154D0F27FAB6AB77302D93D7F683";
        const SUBKEY: &str = "042CF16C4B5014A0F7C5B6F8265B98F8EA3B7702";

        assert_eq!(secret_fingerprint(&armored).unwrap().to_uppercase(), PRIMARY);
        assert!(matches!(import_secret(&armored, None), Err(PgpError::Passphrase(_))));
        assert!(matches!(import_secret(&armored, Some("")), Err(PgpError::Passphrase(_))));
        let e = import_secret(&armored, Some("wrong")).unwrap_err();
        assert!(matches!(e, PgpError::Passphrase(_)) && e.to_string().contains("does not unlock"), "{e}");
        assert!(matches!(import_secret(b"-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nxx\n", None), Err(PgpError::Key(_))));
        assert!(matches!(import_secret(b"not a key", None), Err(PgpError::Key(_))));

        for data in [&armored, &binary] {
            let k = import_secret(data, Some("fixture-passphrase")).unwrap();
            assert_eq!(k.fingerprint.to_uppercase(), PRIMARY);
            // The stored copy needs no passphrase any more.
            let again = import_secret(k.secret_armored.as_bytes(), None).unwrap();
            assert_eq!(again.fingerprint, k.fingerprint);

            let signer = Signer::from_secret_armored(&k.secret_armored).unwrap();
            let mut ring = crate::Keyring::new();
            ring.add_bytes(k.public_armored.as_bytes(), "fixture").unwrap();
            let v = ring.verify_detached(b"hello", signer.sign_detached(b"hello").unwrap().as_bytes()).unwrap();
            assert_eq!(v.primary_fingerprint.to_uppercase(), PRIMARY);
            assert_eq!(v.signer_fingerprint.to_uppercase(), SUBKEY, "signed by the signing subkey");
            let (text, v) = verify_clearsigned(&ring, &signer.clearsign("Origin: x\n").unwrap()).unwrap();
            assert_eq!(text.trim_end(), "Origin: x");
            assert_eq!(v.signer_fingerprint.to_uppercase(), SUBKEY);
        }

        // GnuPG accepts the signatures with the public key as exported by gpg.
        if Command::new("gpg").arg("--version").output().is_ok() {
            let k = import_secret(&armored, Some("fixture-passphrase")).unwrap();
            let signer = Signer::from_secret_armored(&k.secret_armored).unwrap();
            let d = tempfile::tempdir().unwrap();
            std::fs::write(d.path().join("data"), b"hello").unwrap();
            std::fs::write(d.path().join("data.asc"), signer.sign_detached(b"hello").unwrap()).unwrap();
            std::fs::write(d.path().join("InRelease"), signer.clearsign("Origin: x\n").unwrap()).unwrap();
            let home = d.path().join("gnupg");
            std::fs::create_dir(&home).unwrap();
            let gpg = |args: &[&str]| {
                Command::new("gpg").arg("--homedir").arg(&home).arg("--batch").args(args).output().unwrap()
            };
            assert!(gpg(&["--import", dir.join("subkey-protected.pub.asc").to_str().unwrap()]).status.success());
            for args in [
                vec!["--verify", d.path().join("data.asc").to_str().unwrap(), d.path().join("data").to_str().unwrap()],
                vec!["--verify", d.path().join("InRelease").to_str().unwrap()],
            ] {
                let out = gpg(&args);
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            }
        }
    }
}
