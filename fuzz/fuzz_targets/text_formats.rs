//! Smaller formats: version strings, cron expressions, mirror lists,
//! metalinks and rsync's error output.
#![no_main]
use libfuzzer_sys::fuzz_target;
use rr_core::RelPath;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    let (a, b) = text.split_once('\n').unwrap_or((text, ""));
    let _ = rr_rpm::vercmp::rpmvercmp(a, b);
    let _ = rr_rpm::vercmp::glob_match(a, b);
    let _ = rr_rpm::header::split_evr(a);
    let _ = rr_rpm::closure::describe(&rr_rpm::header::Dep { name: a.to_string(), ..Default::default() });
    let _ = rr_deb::closure::parse_relations(a);
    let _ = rr_deb::version::compare(a, b);
    let _ = rr_deb::version::split(a);
    let _ = rr_jobs::cron::Cron::parse(a);
    let _ = rr_fetch::mirrorlist::parse_mirrorlist(text);
    let _ = rr_fetch::mirrorlist::parse_metalink(text);
    let paths: Vec<RelPath> = b.lines().filter_map(|l| RelPath::new(l).ok()).collect();
    let _ = rr_fetch::rsync::fuzz_stderr(a, &paths);
});
