//! Filtering repository metadata down to a subset of packages.

use std::collections::HashSet;
use std::io::{BufRead, Write};

use crate::Result;
use crate::dom::{Elem, rewrite_records, set_attr};

/// Name, epoch, version, release, arch. The epoch is normalised (`""` → `"0"`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Nevra {
    pub name: String,
    pub epoch: String,
    pub version: String,
    pub release: String,
    pub arch: String,
}

impl Nevra {
    pub fn new(name: &str, epoch: &str, version: &str, release: &str, arch: &str) -> Self {
        let epoch = if epoch.is_empty() { "0" } else { epoch };
        Self {
            name: name.into(),
            epoch: epoch.into(),
            version: version.into(),
            release: release.into(),
            arch: arch.into(),
        }
    }
}

/// Keeps the packages of primary.xml whose location is in `keep`.
pub fn filter_primary<R: BufRead, W: Write>(r: R, w: W, keep: &HashSet<String>) -> Result<(u64, W)> {
    let count = keep.len().to_string();
    let mut seen = HashSet::new();
    rewrite_records(
        r,
        w,
        |s| *s = set_attr(s, "packages", &count),
        |e| {
            let loc = e.child("location").and_then(|l| l.attr("href"));
            Ok(loc.is_some_and(|l| keep.contains(&l) && seen.insert(l)))
        },
    )
}

/// Keeps the packages of filelists.xml/other.xml whose `pkgid` is in `keep`.
/// Only the first record of each pkgid is kept.
pub fn filter_by_pkgid<R: BufRead, W: Write>(r: R, w: W, keep: &HashSet<String>) -> Result<(u64, W)> {
    let count = keep.len().to_string();
    let mut seen = HashSet::new();
    rewrite_records(
        r,
        w,
        |s| *s = set_attr(s, "packages", &count),
        |e| Ok(e.attr("pkgid").is_some_and(|id| keep.contains(&id) && seen.insert(id))),
    )
}

/// Removes packages that are not in the repository from updateinfo.xml.
/// Collections without packages and advisories without collections are
/// dropped. Returns the number of advisories kept.
pub fn filter_updateinfo<R: BufRead, W: Write>(r: R, w: W, present: &HashSet<Nevra>) -> Result<(u64, W)> {
    rewrite_records(r, w, |_| {}, |update| Ok(keep_update(update, present)))
}

/// Drops the packages of an `<update>` that are not present (and empty
/// collections); false if none is left.
pub fn keep_update(update: &mut Elem, present: &HashSet<Nevra>) -> bool {
    let mut any = false;
    for pkglist in update.elems_mut().filter(|e| e.name() == "pkglist") {
        pkglist.retain_elems(|coll| {
            if coll.name() != "collection" {
                return true;
            }
            coll.retain_elems(|p| p.name() != "package" || present.contains(&nevra_of(p)));
            let has = coll.elems().any(|p| p.name() == "package");
            any |= has;
            has
        });
    }
    any
}

fn nevra_of(p: &Elem) -> Nevra {
    let a = |n: &str| p.attr(n).unwrap_or_default();
    Nevra::new(&a("name"), &a("epoch"), &a("version"), &a("release"), &a("arch"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::{Compression, decoder};
    use crate::repomd::RepoMd;

    fn open(t: &str) -> Box<dyn BufRead> {
        let dir = rr_testkit::fixture("rpm/v2");
        let md = RepoMd::parse_bytes(&std::fs::read(dir.join("repodata/repomd.xml")).unwrap()).unwrap();
        let d = md.get(t).unwrap();
        let f = std::fs::File::open(dir.join(d.location.as_str())).unwrap();
        decoder(f, Compression::from_path(d.location.as_str())).unwrap()
    }

    #[test]
    fn prunes_fixture_metadata() {
        let pkgs = crate::primary::parse_all(open("primary")).unwrap();
        let kept: Vec<_> = pkgs.iter().filter(|p| !p.name.starts_with("secret")).collect();
        let locs: HashSet<String> = kept.iter().map(|p| p.location.to_string()).collect();
        let ids: HashSet<String> = kept.iter().map(|p| p.checksum.value.clone()).collect();

        let (n, out) = filter_primary(open("primary"), Vec::new(), &locs).unwrap();
        assert_eq!(n as usize, kept.len());
        let again = crate::primary::parse_all(&out[..]).unwrap();
        assert_eq!(again.len(), kept.len());
        assert!(again.iter().all(|p| p.name != "secret-tool"));

        for t in ["filelists", "other"] {
            let (n, out) = filter_by_pkgid(open(t), Vec::new(), &ids).unwrap();
            assert_eq!(n as usize, kept.len(), "{t}");
            let s = String::from_utf8(out).unwrap();
            assert!(s.contains(&format!("packages=\"{}\"", kept.len())));
            assert!(!s.contains("secret-tool"), "{t}");
        }

        let present: HashSet<Nevra> =
            kept.iter().map(|p| Nevra::new(&p.name, &p.epoch, &p.version, &p.release, &p.arch)).collect();
        let (_, out) = filter_updateinfo(open("updateinfo"), Vec::new(), &present).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(!s.contains("secret-tool"), "{s}");
    }
}
