//! deb822 (Packages, Sources), Release and InRelease from upstream.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(paras) = rr_deb::deb822::parse_all(data) {
        let pkgs: Vec<_> = paras.iter().filter_map(rr_deb::closure::DebPackage::from_paragraph).collect();
        let providers: Vec<_> = pkgs.iter().collect();
        let _ = rr_deb::closure::closure(&pkgs, &providers, true);
    }
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = rr_deb::release::Release::parse(text);
        let _ = rr_deb::release::cleartext(text);
    }
});
