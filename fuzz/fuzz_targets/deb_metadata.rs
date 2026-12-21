//! deb822 (Packages, Sources), Release and InRelease from upstream.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = rr_deb::deb822::parse_all(data);
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = rr_deb::release::Release::parse(text);
        let _ = rr_deb::release::cleartext(text);
    }
});
