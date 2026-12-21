//! ID tokens and key sets from an identity provider (or an attacker
//! presenting a token).
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let (token, jwks) = text.split_once('\n').unwrap_or((text, r#"{"keys":[]}"#));
    let _ = rr_auth::jwt::decode_unverified(token);
    if let Ok(keys) = serde_json::from_str::<rr_auth::jwt::JwkSet>(jwks) {
        let _ = rr_auth::jwt::verify(token, &keys);
    }
});
