//! Package filters for strategies `prune` and `rebuild`.

use std::collections::HashMap;

use rr_core::model::{Filters, parse_date};
use rr_rpm::primary::PrimaryPackage;
use rr_rpm::vercmp::{evr_cmp, glob_match};

/// Applies the filters. Input order is preserved.
pub fn apply(pkgs: Vec<PrimaryPackage>, f: &Filters) -> Vec<PrimaryPackage> {
    if f.is_empty() {
        return pkgs;
    }
    let newer = f.newer_than.as_deref().and_then(parse_date);
    let older = f.older_than.as_deref().and_then(parse_date);
    let mut out: Vec<PrimaryPackage> = pkgs
        .into_iter()
        .filter(|p| f.architectures.is_empty() || p.arch == "noarch" || f.architectures.iter().any(|a| a == &p.arch))
        .filter(|p| f.include.is_empty() || f.include.iter().any(|g| glob_match(g, &p.name)))
        .filter(|p| !f.exclude.iter().any(|g| glob_match(g, &p.name)))
        .filter(|p| newer.is_none_or(|t| p.time_build as i64 >= t))
        .filter(|p| older.is_none_or(|t| (p.time_build as i64) < t))
        .collect();
    if let Some(n) = f.keep_newest {
        let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
        for (i, p) in out.iter().enumerate() {
            groups.entry((p.name.clone(), p.arch.clone())).or_default().push(i);
        }
        let mut keep = vec![false; out.len()];
        for idx in groups.values_mut() {
            idx.sort_by(|&a, &b| {
                let (a, b) = (&out[a], &out[b]);
                evr_cmp((&b.epoch, &b.version, &b.release), (&a.epoch, &a.version, &a.release))
            });
            // Equal EVRs (same build listed twice) count as one version.
            let mut versions = 0;
            let mut last: Option<usize> = None;
            for &i in idx.iter() {
                let same = last.is_some_and(|l| {
                    let (a, b) = (&out[l], &out[i]);
                    evr_cmp((&a.epoch, &a.version, &a.release), (&b.epoch, &b.version, &b.release)).is_eq()
                });
                if !same {
                    versions += 1;
                }
                if versions > n as usize {
                    break;
                }
                keep[i] = true;
                last = Some(i);
            }
        }
        let mut i = 0;
        out.retain(|_| {
            i += 1;
            keep[i - 1]
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rr_core::{Checksum, RelPath};

    fn pkg(name: &str, v: &str, arch: &str, t: u64) -> PrimaryPackage {
        PrimaryPackage {
            name: name.into(),
            arch: arch.into(),
            epoch: "0".into(),
            version: v.into(),
            release: "1".into(),
            checksum: rr_sync_sha(name, v, arch),
            location: RelPath::new(&format!("Packages/{name}-{v}-1.{arch}.rpm")).unwrap(),
            location_base: None,
            size_package: 1,
            time_file: t,
            time_build: t,
            source_rpm: None,
        }
    }

    fn rr_sync_sha(a: &str, b: &str, c: &str) -> Checksum {
        Checksum::of(rr_core::ChecksumAlgo::Sha256, format!("{a}{b}{c}").as_bytes())
    }

    fn names(v: &[PrimaryPackage]) -> Vec<String> {
        v.iter().map(|p| format!("{}-{}.{}", p.name, p.version, p.arch)).collect()
    }

    #[test]
    fn filters() {
        let all = vec![
            pkg("a", "1.9", "x86_64", 100),
            pkg("a", "1.10", "x86_64", 200),
            pkg("a", "1.2", "x86_64", 50),
            pkg("a", "1.10", "aarch64", 200),
            pkg("b-devel", "1", "noarch", 300),
            pkg("kernel", "5", "x86_64", 400),
        ];
        let f = Filters { architectures: vec!["x86_64".into()], ..Default::default() };
        assert_eq!(
            names(&apply(all.clone(), &f)),
            ["a-1.9.x86_64", "a-1.10.x86_64", "a-1.2.x86_64", "b-devel-1.noarch", "kernel-5.x86_64"]
        );
        let f = Filters { keep_newest: Some(2), ..Default::default() };
        assert_eq!(
            names(&apply(all.clone(), &f)),
            ["a-1.9.x86_64", "a-1.10.x86_64", "a-1.10.aarch64", "b-devel-1.noarch", "kernel-5.x86_64"]
        );
        let f =
            Filters { include: vec!["a".into(), "k*".into()], exclude: vec!["kernel".into()], ..Default::default() };
        assert_eq!(names(&apply(all.clone(), &f)), ["a-1.9.x86_64", "a-1.10.x86_64", "a-1.2.x86_64", "a-1.10.aarch64"]);
        let f = Filters {
            newer_than: Some("1970-01-01".into()),
            older_than: Some("1970-01-01".into()),
            ..Default::default()
        };
        assert!(apply(all.clone(), &f).is_empty());
    }
}
