//! Our createrepo output must be semantically identical to createrepo_c's.
//! Skipped when createrepo_c is not installed.

use std::collections::BTreeMap;
use std::path::Path;

use rr_rpm::compress::{Compression, decoder};
use rr_rpm::createrepo::{Options, createrepo};
use rr_rpm::dom::{Elem, Node, rewrite_records};
use rr_rpm::repomd::RepoMd;

fn canon(e: &Elem, out: &mut String) {
    out.push('<');
    out.push_str(&e.name());
    let mut attrs: Vec<(String, String)> = e
        .start
        .attributes()
        .flatten()
        .map(|a| {
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).unwrap().into_owned();
            (String::from_utf8_lossy(a.key.local_name().as_ref().as_bytes()).into_owned(), v)
        })
        .collect();
    attrs.sort();
    for (k, v) in attrs {
        out.push_str(&format!(" {k}={v:?}"));
    }
    out.push('>');
    out.push_str(e.text().trim());
    for c in &e.children {
        if let Node::Elem(c) = c {
            canon(c, out);
        }
    }
    out.push_str("</>");
}

fn records(repo: &Path, t: &str) -> BTreeMap<String, String> {
    let md = RepoMd::parse_bytes(&std::fs::read(repo.join("repodata/repomd.xml")).unwrap()).unwrap();
    let d = md.get(t).unwrap();
    let f = std::fs::File::open(repo.join(d.location.as_str())).unwrap();
    let r = decoder(f, Compression::from_path(d.location.as_str())).unwrap();
    let mut out = BTreeMap::new();
    rewrite_records(
        r,
        std::io::sink(),
        |_| {},
        |e| {
            let id = e.attr("pkgid").or_else(|| e.child("checksum").map(|c| c.text())).unwrap();
            let mut s = String::new();
            canon(e, &mut s);
            out.insert(id, s);
            Ok(false)
        },
    )
    .unwrap();
    out
}

#[test]
fn matches_createrepo_c() {
    if !rr_testkit::have_program("createrepo_c") {
        eprintln!("createrepo_c not installed, skipping");
        return;
    }
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    for d in [&a, &b] {
        rr_testkit::copy_dir(&rr_testkit::fixture("rpm/v2/Packages"), &d.path().join("Packages")).unwrap();
        // Fixed mtimes: both tools put them into <time file>.
        for e in std::fs::read_dir(d.path().join("Packages")).unwrap() {
            let f = std::fs::File::options().write(true).open(e.unwrap().path()).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_767_225_600)).unwrap();
        }
    }
    let st = std::process::Command::new("createrepo_c")
        .args(["-q", "--general-compress-type", "gz"])
        .arg(a.path())
        .status()
        .unwrap();
    assert!(st.success());
    createrepo(b.path(), &Options::default()).unwrap();
    for t in ["primary", "filelists", "other"] {
        let (ra, rb) = (records(a.path(), t), records(b.path(), t));
        assert_eq!(ra.len(), 7);
        for (k, v) in &ra {
            assert_eq!(Some(v), rb.get(k), "{t} record {k}");
        }
        assert_eq!(ra.len(), rb.len());
    }
}
