//! repomd.xml, primary.xml and the record filters of prune (filelists,
//! other, updateinfo), all from an upstream we do not trust.
#![no_main]
use std::collections::HashSet;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = rr_rpm::repomd::RepoMd::parse_bytes(data);
    let _ = rr_rpm::primary::parse_all(data);
    // Dependencies and the closure check over them (rich dependencies too).
    let mut pkgs = Vec::new();
    let _ = rr_rpm::closure::parse_primary(data, |p| {
        pkgs.push(p);
        Ok(())
    });
    let providers: Vec<_> = pkgs.iter().collect();
    let files = rr_rpm::closure::missing_files(&pkgs, &providers);
    let _ = rr_rpm::closure::find_files(data, &files);
    let _ = rr_rpm::closure::closure(&pkgs, &providers, &files, true);
    let keep: HashSet<String> = ["a".to_string()].into();
    let _ = rr_rpm::prune::filter_primary(data, Vec::new(), &keep);
    let _ = rr_rpm::prune::filter_by_pkgid(data, Vec::new(), &keep);
    let _ = rr_rpm::prune::filter_updateinfo(data, Vec::new(), &HashSet::new());
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = rr_rpm::treeinfo::parse_checksums(text);
        let _ = rr_rpm::modules::prune_modules(text, &HashSet::new());
    }
});
