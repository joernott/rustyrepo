//! RPM package headers (uploads and rebuilt repositories).
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = rr_rpm::header::read_package(data);
});
