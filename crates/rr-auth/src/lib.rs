//! Authentication for the admin listener: roles, password hashing, login
//! limits, LDAP (Active Directory, Samba AD, OpenLDAP) and OIDC.

pub mod jwt;
pub mod ldap;
pub mod limiter;
pub mod oidc;

use std::fmt;
use std::str::FromStr;

use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use rr_core::auth_config::RoleMap;
use serde::{Deserialize, Serialize};

pub use limiter::LoginLimiter;

/// What a principal may do. Ordered: each role includes the ones below.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Read everything except secrets, tokens and the audit log.
    Viewer,
    /// Viewer, plus syncs, uploads, promotion, job cancellation.
    Operator,
    /// Everything.
    Admin,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Viewer, Role::Operator, Role::Admin];

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Viewer => "viewer",
            Role::Operator => "operator",
            Role::Admin => "admin",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "viewer" => Ok(Role::Viewer),
            "operator" => Ok(Role::Operator),
            "admin" => Ok(Role::Admin),
            _ => Err(format!("unknown role {s:?} (viewer, operator, admin)")),
        }
    }
}

/// The highest role any of `groups` grants, using `matches(configured,
/// actual)` to compare group names.
pub fn map_role<'a>(
    map: &RoleMap,
    groups: impl IntoIterator<Item = &'a str> + Clone,
    matches: impl Fn(&str, &str) -> bool,
) -> Option<Role> {
    [(Role::Admin, &map.admin), (Role::Operator, &map.operator), (Role::Viewer, &map.viewer)]
        .into_iter()
        .find(|(_, wanted)| wanted.iter().any(|w| groups.clone().into_iter().any(|g| matches(w, g))))
        .map(|(r, _)| r)
}

/// Random bytes as lowercase hex.
pub fn random_hex(bytes: usize) -> String {
    let mut r = vec![0u8; bytes];
    getrandom::fill(&mut r).expect("system RNG");
    r.iter().map(|b| format!("{b:02x}")).collect()
}

/// Random bytes as base64url (for OIDC state, nonce, PKCE verifier).
pub fn random_b64(bytes: usize) -> String {
    use base64::Engine;
    let mut r = vec![0u8; bytes];
    getrandom::fill(&mut r).expect("system RNG");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r)
}

/// argon2id PHC string.
pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).expect("system RNG");
    argon2::Argon2::default().hash_password_with_salt(password.as_bytes(), &salt).expect("argon2").to_string()
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| argon2::Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

/// A hash to verify against when the account does not exist, so that
/// unknown and known users take the same time.
pub fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password("rustyrepo-dummy-password"))
}

/// Rejects login names that cannot be valid (empty, too long, control
/// characters).
pub fn valid_username(u: &str) -> bool {
    !u.is_empty() && u.len() <= 256 && !u.chars().any(char::is_control)
}

/// POSTs `body` as JSON to `url` in the background (root login alerts).
/// Failures are logged.
pub fn notify_webhook(url: &str, body: serde_json::Value) {
    rr_fetch::http::init_crypto();
    let url = url.to_string();
    tokio::spawn(async move {
        let client = match reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build() {
            Ok(c) => c,
            Err(e) => return tracing::warn!("webhook {url}: {e}"),
        };
        match client.post(&url).json(&body).send().await {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => tracing::warn!("webhook {url}: HTTP {}", r.status()),
            Err(e) => tracing::warn!("webhook {url}: {e}"),
        }
    });
}

/// Compares two byte strings in constant time.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles() {
        assert!(Role::Admin > Role::Operator && Role::Operator > Role::Viewer);
        for r in Role::ALL {
            assert_eq!(r.as_str().parse::<Role>().unwrap(), r);
        }
        assert!("root".parse::<Role>().is_err());

        let map = RoleMap { admin: vec!["admins".into()], operator: vec!["ops".into()], viewer: vec!["staff".into()] };
        let eq = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
        assert_eq!(map_role(&map, ["staff", "OPS"], eq), Some(Role::Operator));
        assert_eq!(map_role(&map, ["staff", "admins"], eq), Some(Role::Admin));
        assert_eq!(map_role(&map, ["other"], eq), None);
        assert_eq!(map_role(&map, std::iter::empty::<&str>(), eq), None);
    }

    #[test]
    fn passwords_and_helpers() {
        let p = hash_password("s3cret");
        assert!(p.starts_with("$argon2id$"));
        assert!(verify_password(&p, "s3cret"));
        assert!(!verify_password(&p, "wrong"));
        assert!(!verify_password("garbage", "s3cret"));
        assert!(!verify_password(dummy_hash(), ""));
        assert_eq!(random_hex(16).len(), 32);
        assert_eq!(random_b64(32).len(), 43);
        assert!(valid_username("alice") && !valid_username("") && !valid_username("a\nb"));
        assert!(
            constant_time_eq(b"abc", b"abc") && !constant_time_eq(b"abc", b"abd") && !constant_time_eq(b"a", b"ab")
        );
    }
}
