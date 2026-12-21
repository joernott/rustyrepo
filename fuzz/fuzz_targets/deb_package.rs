//! .deb files (ar archive, compressed control.tar) from uploads.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(control) = rr_deb::debfile::read_control(data) {
        let _ = rr_deb::debfile::pool_path("main", &control);
    }
});
