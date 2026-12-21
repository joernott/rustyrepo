//! API authentication with service-account tokens (phase 4) and password
//! hashing for content users.
//!
//! Tokens look like `rr_<64 hex>`; only their SHA-256 is stored.

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rr_core::{Checksum, ChecksumAlgo};

use crate::AppState;

/// Who made an API request (request extension).
#[derive(Debug, Clone)]
pub struct Actor(pub String);

/// A new random token (shown once) and its stored hash.
pub fn new_token() -> (String, String) {
    let mut r = [0u8; 32];
    getrandom::fill(&mut r).expect("system RNG");
    let token = format!("rr_{}", r.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let hash = token_hash(&token);
    (token, hash)
}

pub fn token_hash(token: &str) -> String {
    Checksum::of(ChecksumAlgo::Sha256, token.as_bytes()).value
}

pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("system RNG");
    argon2::Argon2::default().hash_password_with_salt(password.as_bytes(), &salt).expect("argon2").to_string()
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| argon2::Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// Standard base64 (with or without padding).
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for chunk in s.chunks(4) {
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            n |= val(*c)? << (18 - 6 * i);
        }
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        match chunk.len() {
            4 => out.extend_from_slice(&bytes),
            3 => out.extend_from_slice(&bytes[..2]),
            2 => out.push(bytes[0]),
            _ => return None,
        }
    }
    Some(out)
}

fn unauthorized(msg: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer realm=\"rustyrepo\"")],
        axum::Json(serde_json::json!({"error": msg})),
    )
        .into_response()
}

/// Requires a valid `Authorization: Bearer <token>`.
pub async fn require_token(State(state): State<AppState>, mut req: Request, next: Next) -> Response {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")))
        .map(str::trim);
    let Some(token) = token else {
        return unauthorized("missing bearer token");
    };
    match state.runner.context().db.use_api_token(&token_hash(token)).await {
        Ok(Some(t)) => {
            req.extensions_mut().insert(Actor(format!("token:{}", t.name)));
            next.run(req).await
        }
        Ok(None) => unauthorized("invalid token"),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_passwords() {
        let (t, h) = new_token();
        assert!(t.starts_with("rr_") && t.len() == 67);
        assert_eq!(token_hash(&t), h);
        let p = hash_password("s3cret");
        assert!(p.starts_with("$argon2id$"));
        assert!(verify_password(&p, "s3cret"));
        assert!(!verify_password(&p, "wrong"));
        assert!(!verify_password("garbage", "s3cret"));
    }

    #[test]
    fn base64() {
        assert_eq!(base64_decode("YWxpY2U6czNjcmV0").unwrap(), b"alice:s3cret");
        assert_eq!(base64_decode("YQ==").unwrap(), b"a");
        assert_eq!(base64_decode("YWI=").unwrap(), b"ab");
        assert!(base64_decode("!!!!").is_none());
    }
}
