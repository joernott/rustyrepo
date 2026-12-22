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
            Box::new(SignedPublicKey::from_bytes_many(Cursor::new(strip_trust_packets(data)))?)
        };
        for key in iter {
            // Only keys whose self-signatures are valid, with the subkeys
            // whose bindings are valid.
            if let Some(key) = self_certified(key?) {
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
        for sig in &sigs {
            for key in &self.keys {
                match sig.verify(&key.primary_key, data) {
                    Ok(()) => {
                        let f = fpr(&key.primary_key.fingerprint());
                        return Ok(Verified { primary_fingerprint: f.clone(), signer_fingerprint: f });
                    }
                    // The library's text ("assertion failed: ...") says nothing to an operator.
                    Err(e) => tracing::debug!("signature check with {}: {e}", fpr(&key.primary_key.fingerprint())),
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
        Err(PgpError::BadSignature(
            "the signed file does not match a signature of a trusted key (changed after signing, or signed with another key)"
                .into(),
        ))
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

/// Removes GnuPG trust packets (tag 12) from a binary keyring. Old-style
/// `pubring.gpg` files (e.g. Ubuntu's archive keyring) contain them, and the
/// OpenPGP parser would otherwise drop the user IDs that follow. Returns the
/// input unchanged if it cannot be split into packets.
fn strip_trust_packets(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let ctb = data[i];
        if ctb & 0x80 == 0 {
            return data.to_vec();
        }
        let (tag, header, body) = if ctb & 0x40 == 0 {
            // Old format: length type in the low two bits.
            let tag = (ctb >> 2) & 0x0f;
            let n = match ctb & 3 {
                0 => 1,
                1 => 2,
                2 => 4,
                _ => return data.to_vec(),
            };
            let Some(len) = data.get(i + 1..i + 1 + n) else { return data.to_vec() };
            (tag, 1 + n, len.iter().fold(0usize, |a, b| (a << 8) | *b as usize))
        } else {
            let tag = ctb & 0x3f;
            match data.get(i + 1).copied() {
                Some(b @ 0..192) => (tag, 2, b as usize),
                Some(b @ 192..224) => match data.get(i + 2) {
                    Some(c) => (tag, 3, ((b as usize - 192) << 8) + *c as usize + 192),
                    None => return data.to_vec(),
                },
                Some(255) => match data.get(i + 2..i + 6) {
                    Some(l) => (tag, 6, l.iter().fold(0usize, |a, b| (a << 8) | *b as usize)),
                    None => return data.to_vec(),
                },
                // Partial body lengths do not occur in keys.
                _ => return data.to_vec(),
            }
        };
        let end = i + header + body;
        if end > data.len() {
            return data.to_vec();
        }
        if tag != 12 {
            out.extend_from_slice(&data[i..end]);
        }
        i = end;
    }
    out
}

/// Checks self-signatures and subkey bindings, ignoring third-party
/// certifications (which rPGP's `verify_bindings` would require to verify,
/// e.g. Debian's archive keys are certified by other Debian keys). Subkeys
/// with invalid bindings are dropped.
fn self_certified(mut key: SignedPublicKey) -> Option<SignedPublicKey> {
    let primary_id = key.primary_key.legacy_key_id();
    let primary_fpr = key.primary_key.fingerprint();
    let own = |sig: &pgp::packet::Signature| {
        let ids = sig.issuer_key_id();
        let fprs = sig.issuer_fingerprint();
        (ids.is_empty() && fprs.is_empty()) || ids.contains(&&primary_id) || fprs.contains(&&primary_fpr)
    };
    for u in &mut key.details.users {
        u.signatures.retain(own);
    }
    key.details.users.retain(|u| !u.signatures.is_empty());
    for a in &mut key.details.user_attributes {
        a.signatures.retain(own);
    }
    key.details.user_attributes.retain(|a| !a.signatures.is_empty());
    key.details.verify_bindings(&key.primary_key).ok()?;
    let primary = key.primary_key.clone();
    key.public_subkeys.retain(|s| s.verify_bindings(&primary).is_ok());
    Some(key)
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

    /// Debian's archive keys carry certifications by other Debian keys that
    /// are not in the keyring; they must still be usable.
    #[test]
    fn third_party_certified_key() {
        let k = Keyring::from_files(&[fixture("keys/third-party/debian-13-archive-automatic.asc")]).unwrap();
        assert_eq!(k.fingerprints(), ["04B54C3CDCA79751B16BC6B5225629DF75B188BD"]);
        let msg = std::fs::read_to_string(fixture("keys/third-party/debian-trixie-updates.InRelease")).unwrap();
        let (text, v) = crate::sign::verify_clearsigned(&k, &msg).unwrap();
        assert_eq!(v.signer_fingerprint, "B8E5F13176D2A7A75220028078DBA3BC47EF2265");
        assert!(text.contains("Codename: trixie-updates"));
        let tampered = msg.replacen("Codename: trixie-updates", "Codename: trixie-updatez", 1);
        assert!(crate::sign::verify_clearsigned(&k, &tampered).is_err());
    }

    #[test]
    fn trust_packets_are_skipped() {
        let armored = std::fs::read(fixture("keys/test-key.pub.asc")).unwrap();
        let (key, _) = SignedPublicKey::from_armor_single(Cursor::new(armored)).unwrap();
        let bin = pgp::ser::Serialize::to_bytes(&key).unwrap();
        // Insert an old-format trust packet after every packet, as GnuPG 1 did.
        let mut with_trust = Vec::new();
        let mut i = 0;
        while i < bin.len() {
            let one = packet_len(&bin[i..]);
            with_trust.extend_from_slice(&bin[i..i + one]);
            with_trust.extend_from_slice(&[0xb0, 2, 0, 0]);
            i += one;
        }
        assert_eq!(strip_trust_packets(&with_trust), bin);
        let mut k = Keyring::new();
        assert_eq!(k.add_bytes(&with_trust, "t").unwrap(), 1);
    }

    fn packet_len(d: &[u8]) -> usize {
        // Test helper: length of the first packet (new or old format, no partial lengths).
        if d[0] & 0x40 == 0 {
            let n = [1, 2, 4][(d[0] & 3) as usize];
            1 + n + d[1..1 + n].iter().fold(0usize, |a, b| (a << 8) | *b as usize)
        } else if d[1] < 192 {
            2 + d[1] as usize
        } else if d[1] < 224 {
            3 + ((d[1] as usize - 192) << 8) + d[2] as usize + 192
        } else {
            6 + d[2..6].iter().fold(0usize, |a, b| (a << 8) | *b as usize)
        }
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
