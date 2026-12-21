//! JSON Web Token signature verification (JWS compact form) against a JSON
//! Web Key Set, using `aws-lc-rs`. Supports RS256/384/512, PS256/384/512,
//! ES256/384 and EdDSA (Ed25519). Claims are checked by the caller.

use aws_lc_rs::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey, VerificationAlgorithm};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum JwtError {
    #[error("malformed token: {0}")]
    Malformed(&'static str),
    #[error("unsupported algorithm {0}")]
    Algorithm(String),
    #[error("no key {0} in the key set")]
    UnknownKey(String),
    #[error("invalid signature")]
    Signature,
}

/// One key of a JWKS. Unknown members are ignored.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Jwk {
    pub kty: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub use_: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crv: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct JwkSet {
    pub keys: Vec<Jwk>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Header {
    pub alg: String,
    #[serde(default)]
    pub kid: Option<String>,
}

fn b64(s: &str) -> Result<Vec<u8>, JwtError> {
    URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).map_err(|_| JwtError::Malformed("base64"))
}

/// Splits a token and decodes header and claims without verifying.
pub fn decode_unverified(token: &str) -> Result<(Header, Value), JwtError> {
    let mut parts = token.split('.');
    let (Some(h), Some(c), Some(_), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(JwtError::Malformed("expected three parts"));
    };
    let header: Header = serde_json::from_slice(&b64(h)?).map_err(|_| JwtError::Malformed("header"))?;
    let claims: Value = serde_json::from_slice(&b64(c)?).map_err(|_| JwtError::Malformed("claims"))?;
    if !claims.is_object() {
        return Err(JwtError::Malformed("claims are not an object"));
    }
    Ok((header, claims))
}

enum Verifier {
    Rsa(&'static signature::RsaParameters),
    Ec(&'static signature::EcdsaVerificationAlgorithm, &'static str, usize),
    Ed25519,
}

fn verifier(alg: &str) -> Result<Verifier, JwtError> {
    Ok(match alg {
        "RS256" => Verifier::Rsa(&signature::RSA_PKCS1_2048_8192_SHA256),
        "RS384" => Verifier::Rsa(&signature::RSA_PKCS1_2048_8192_SHA384),
        "RS512" => Verifier::Rsa(&signature::RSA_PKCS1_2048_8192_SHA512),
        "PS256" => Verifier::Rsa(&signature::RSA_PSS_2048_8192_SHA256),
        "PS384" => Verifier::Rsa(&signature::RSA_PSS_2048_8192_SHA384),
        "PS512" => Verifier::Rsa(&signature::RSA_PSS_2048_8192_SHA512),
        "ES256" => Verifier::Ec(&signature::ECDSA_P256_SHA256_FIXED, "P-256", 32),
        "ES384" => Verifier::Ec(&signature::ECDSA_P384_SHA384_FIXED, "P-384", 48),
        "EdDSA" | "Ed25519" => Verifier::Ed25519,
        other => return Err(JwtError::Algorithm(other.to_string())),
    })
}

fn verify_with(v: &Verifier, key: &Jwk, msg: &[u8], sig: &[u8]) -> Option<bool> {
    let field = |f: &Option<String>| f.as_deref().and_then(|s| b64(s).ok());
    Some(match v {
        Verifier::Rsa(params) => {
            if key.kty != "RSA" {
                return None;
            }
            let pk = RsaPublicKeyComponents { n: field(&key.n)?, e: field(&key.e)? };
            pk.verify(params, msg, sig).is_ok()
        }
        Verifier::Ec(alg, crv, len) => {
            if key.kty != "EC" || key.crv.as_deref() != Some(*crv) {
                return None;
            }
            let (x, y) = (field(&key.x)?, field(&key.y)?);
            if x.len() != *len || y.len() != *len {
                return None;
            }
            let point = [&[4u8][..], &x, &y].concat();
            UnparsedPublicKey::new(*alg as &dyn VerificationAlgorithm, point).verify(msg, sig).is_ok()
        }
        Verifier::Ed25519 => {
            if key.kty != "OKP" || key.crv.as_deref() != Some("Ed25519") {
                return None;
            }
            UnparsedPublicKey::new(&signature::ED25519, field(&key.x)?).verify(msg, sig).is_ok()
        }
    })
}

/// Verifies the signature and returns the claims.
pub fn verify(token: &str, keys: &JwkSet) -> Result<Value, JwtError> {
    let (header, claims) = decode_unverified(token)?;
    let v = verifier(&header.alg)?;
    let (msg, sig) = token.rsplit_once('.').ok_or(JwtError::Malformed("no signature"))?;
    let sig = b64(sig)?;
    let candidates: Vec<&Jwk> = keys
        .keys
        .iter()
        .filter(|k| header.kid.is_none() || k.kid == header.kid)
        .filter(|k| k.use_.as_deref().is_none_or(|u| u == "sig"))
        .filter(|k| k.alg.as_deref().is_none_or(|a| a == header.alg))
        .collect();
    let mut usable = false;
    for k in candidates {
        match verify_with(&v, k, msg.as_bytes(), &sig) {
            Some(true) => return Ok(claims),
            Some(false) => usable = true,
            None => {}
        }
    }
    if usable { Err(JwtError::Signature) } else { Err(JwtError::UnknownKey(header.kid.unwrap_or_default())) }
}

/// Signing, for tests (mock identity providers).
#[doc(hidden)]
pub mod testing {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{EcdsaKeyPair, Ed25519KeyPair, KeyPair, RsaKeyPair};

    use super::*;

    pub enum Signer {
        Rsa(String, RsaKeyPair),
        Ec(String, EcdsaKeyPair),
        Ed(String, Ed25519KeyPair),
    }

    fn enc(b: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(b)
    }

    impl Signer {
        /// RSA from a PKCS#8 DER key.
        pub fn rsa(kid: &str, pkcs8: &[u8]) -> Self {
            Self::Rsa(kid.into(), RsaKeyPair::from_pkcs8(pkcs8).expect("RSA key"))
        }
        pub fn es256(kid: &str) -> Self {
            let alg = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
            let rng = SystemRandom::new();
            let doc = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
            Self::Ec(kid.into(), EcdsaKeyPair::from_pkcs8(alg, doc.as_ref()).unwrap())
        }
        pub fn ed25519(kid: &str) -> Self {
            let doc = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
            Self::Ed(kid.into(), Ed25519KeyPair::from_pkcs8(doc.as_ref()).unwrap())
        }

        pub fn alg(&self) -> &'static str {
            match self {
                Self::Rsa(..) => "RS256",
                Self::Ec(..) => "ES256",
                Self::Ed(..) => "EdDSA",
            }
        }

        pub fn jwk(&self) -> Jwk {
            match self {
                Self::Rsa(kid, k) => {
                    let c: RsaPublicKeyComponents<Vec<u8>> = k.public_key().into();
                    Jwk {
                        kty: "RSA".into(),
                        kid: Some(kid.clone()),
                        alg: Some("RS256".into()),
                        use_: Some("sig".into()),
                        n: Some(enc(&c.n)),
                        e: Some(enc(&c.e)),
                        ..Default::default()
                    }
                }
                Self::Ec(kid, k) => {
                    let p = k.public_key().as_ref();
                    Jwk {
                        kty: "EC".into(),
                        kid: Some(kid.clone()),
                        crv: Some("P-256".into()),
                        x: Some(enc(&p[1..33])),
                        y: Some(enc(&p[33..65])),
                        ..Default::default()
                    }
                }
                Self::Ed(kid, k) => Jwk {
                    kty: "OKP".into(),
                    kid: Some(kid.clone()),
                    crv: Some("Ed25519".into()),
                    x: Some(enc(k.public_key().as_ref())),
                    ..Default::default()
                },
            }
        }

        pub fn sign(&self, claims: &Value) -> String {
            let kid = match self {
                Self::Rsa(k, _) | Self::Ec(k, _) | Self::Ed(k, _) => k,
            };
            let header = serde_json::json!({"alg": self.alg(), "typ": "JWT", "kid": kid});
            let input = format!("{}.{}", enc(header.to_string().as_bytes()), enc(claims.to_string().as_bytes()));
            let rng = SystemRandom::new();
            let sig = match self {
                Self::Rsa(_, k) => {
                    let mut sig = vec![0; k.public_modulus_len()];
                    k.sign(&signature::RSA_PKCS1_SHA256, &rng, input.as_bytes(), &mut sig).unwrap();
                    sig
                }
                Self::Ec(_, k) => k.sign(&rng, input.as_bytes()).unwrap().as_ref().to_vec(),
                Self::Ed(_, k) => k.sign(input.as_bytes()).as_ref().to_vec(),
            };
            format!("{input}.{}", enc(&sig))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::testing::Signer;
    use super::*;

    const RSA: &[u8] = include_bytes!("../tests/fixtures/rsa-test-key.pk8");

    #[test]
    fn all_key_types_verify() {
        for s in [Signer::rsa("r1", RSA), Signer::es256("e1"), Signer::ed25519("d1")] {
            let other = Signer::ed25519("x");
            let set = JwkSet { keys: vec![other.jwk(), s.jwk()] };
            let claims = json!({"sub": "alice", "n": 1});
            let t = s.sign(&claims);
            assert_eq!(verify(&t, &set).unwrap(), claims, "{}", s.alg());

            // Tampered claims.
            let mut parts: Vec<&str> = t.split('.').collect();
            let forged = URL_SAFE_NO_PAD.encode(json!({"sub": "mallory"}).to_string());
            parts[1] = &forged;
            assert_eq!(verify(&parts.join("."), &set), Err(JwtError::Signature), "{}", s.alg());

            // Key not in the set.
            let only_other = JwkSet { keys: vec![other.jwk()] };
            assert!(matches!(verify(&t, &only_other), Err(JwtError::UnknownKey(_))));
        }
    }

    #[test]
    fn rejects_alg_none_and_garbage() {
        let s = Signer::ed25519("k");
        let set = JwkSet { keys: vec![s.jwk()] };
        let h = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","kid":"k"}"#);
        let c = URL_SAFE_NO_PAD.encode(r#"{"sub":"a"}"#);
        assert_eq!(verify(&format!("{h}.{c}."), &set), Err(JwtError::Algorithm("none".into())));
        let h = URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256","kid":"k"}"#);
        assert!(matches!(verify(&format!("{h}.{c}.AAAA"), &set), Err(JwtError::Algorithm(_))));
        assert!(matches!(verify("a.b", &set), Err(JwtError::Malformed(_))));
        assert!(matches!(verify("!!.!!.!!", &set), Err(JwtError::Malformed(_))));
        // A key whose type does not fit the algorithm is never used.
        let rsa_token = Signer::rsa("k", RSA).sign(&json!({"sub": "a"}));
        assert!(matches!(verify(&rsa_token, &set), Err(JwtError::UnknownKey(_))));
    }
}
