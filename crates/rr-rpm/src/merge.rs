//! Merging the extra metadata of several upstream repositories into one
//! rebuilt repository: updateinfo (first advisory id wins, pruned to the
//! packages present) and comps (groups, categories and environments with
//! the same id are combined).

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};

use crate::Result;
use crate::dom::{Elem, Node, merge_records, read_records};
use crate::prune::{Nevra, keep_update};

/// Merges updateinfo.xml streams. Returns the number of advisories written.
pub fn merge_updateinfo<'a, W: Write>(
    inputs: Vec<Box<dyn BufRead + 'a>>,
    w: W,
    present: &HashSet<Nevra>,
) -> Result<(u64, W)> {
    let mut seen = HashSet::new();
    merge_records(inputs, w, |u| {
        let id = u.child("id").map(Elem::text).unwrap_or_default();
        Ok(keep_update(u, present) && (id.is_empty() || seen.insert(id)))
    })
}

fn comps_key(e: &Elem) -> Option<(String, String)> {
    let kind = e.name();
    match kind.as_str() {
        "group" | "category" | "environment" => Some((kind, e.child("id")?.text().trim().to_string())),
        "langpacks" => Some((kind, String::new())),
        _ => None,
    }
}

/// Adds the list entries of `from` missing in `into`: `packagereq` of a
/// group, `groupid` of a category or environment, `match` of langpacks.
fn union(into: &mut Elem, from: &Elem) {
    let entry_key = |e: &Elem| match e.name().as_str() {
        "match" => e.attr("name").unwrap_or_default(),
        _ => e.text().trim().to_string(),
    };
    if into.name() == "langpacks" {
        let have: HashSet<String> = into.elems().map(entry_key).collect();
        for m in from.elems().filter(|m| !have.contains(&entry_key(m))) {
            into.children.push(Node::Elem(m.clone()));
        }
        return;
    }
    for list in from.elems().filter(|l| matches!(l.name().as_str(), "packagelist" | "grouplist" | "optionlist")) {
        let name = list.name();
        if let Some(target) = into.elems_mut().find(|l| l.name() == name) {
            let have: HashSet<String> = target.elems().map(entry_key).collect();
            for entry in list.elems().filter(|e| !have.contains(&entry_key(e))) {
                target.children.push(Node::Elem(entry.clone()));
            }
            continue;
        }
        into.children.push(Node::Elem(list.clone()));
    }
}

/// Merges comps.xml documents (uncompressed, in memory: comps is small).
/// Returns the number of records written.
pub fn merge_comps<W: Write>(inputs: &[Vec<u8>], w: W) -> Result<(u64, W)> {
    let mut merged: HashMap<(String, String), Elem> = HashMap::new();
    for doc in inputs {
        for r in read_records(&doc[..])? {
            if let Some(k) = comps_key(&r) {
                match merged.get_mut(&k) {
                    Some(m) => union(m, &r),
                    None => {
                        merged.insert(k, r);
                    }
                }
            }
        }
    }
    let mut written = HashSet::new();
    let readers: Vec<Box<dyn BufRead + '_>> = inputs.iter().map(|d| Box::new(&d[..]) as Box<dyn BufRead>).collect();
    merge_records(readers, w, |e| {
        Ok(match comps_key(e) {
            Some(k) => {
                if !written.insert(k.clone()) {
                    return Ok(false);
                }
                *e = merged.remove(&k).unwrap_or_else(|| e.clone());
                true
            }
            None => true,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comps_groups_are_combined() {
        let a = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE comps PUBLIC "-//Red Hat, Inc.//DTD Comps info//EN" "comps.dtd">
<comps>
  <group><id>tools</id><name>Tools</name><packagelist><packagereq type="default">hello</packagereq></packagelist></group>
  <category><id>apps</id><grouplist><groupid>tools</groupid></grouplist></category>
  <langpacks><match name="hello" install="hello-langpack-%s"/></langpacks>
</comps>"#
            .to_vec();
        let b = br#"<?xml version="1.0"?>
<comps>
  <group><id>tools</id><name>Other name</name><packagelist><packagereq>hello</packagereq><packagereq type="optional">world</packagereq></packagelist></group>
  <group><id>extra</id><name>Extra</name></group>
  <environment><id>ws</id><grouplist><groupid>tools</groupid></grouplist></environment>
  <langpacks><match name="world" install="world-%s"/><match name="hello" install="ignored-%s"/></langpacks>
</comps>"#
            .to_vec();
        let (n, out) = merge_comps(&[a, b], Vec::new()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(n, 5, "{out}");
        assert!(out.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE comps"), "{out}");
        // The first repository's name and attributes win; entries are added.
        assert!(out.contains("<name>Tools</name>") && !out.contains("Other name"), "{out}");
        assert!(out.contains(r#"<packagereq type="default">hello</packagereq>"#), "{out}");
        assert!(out.contains(r#"<packagereq type="optional">world</packagereq>"#), "{out}");
        assert_eq!(out.matches("<packagereq").count(), 2, "{out}");
        assert!(out.contains("<id>extra</id>") && out.contains("<id>ws</id>"), "{out}");
        assert!(out.contains("world-%s") && !out.contains("ignored-%s"), "{out}");
        assert!(out.trim_end().ends_with("</comps>"));
        // The result parses again.
        assert_eq!(read_records(out.as_bytes()).unwrap().len(), 5);
    }

    #[test]
    fn updateinfo_first_id_wins_and_is_pruned() {
        let a = br#"<?xml version="1.0" encoding="UTF-8"?>
<updates>
<update type="security"><id>RHSA-1</id><title>first</title><pkglist><collection><package name="hello" epoch="0" version="1" release="1" arch="noarch"/></collection></pkglist></update>
<update type="bugfix"><id>RHBA-2</id><pkglist><collection><package name="gone" epoch="0" version="1" release="1" arch="noarch"/></collection></pkglist></update>
</updates>"#;
        let b = br#"<updates>
<update type="security"><id>RHSA-1</id><title>duplicate</title><pkglist><collection><package name="hello" epoch="0" version="1" release="1" arch="noarch"/></collection></pkglist></update>
<update type="enhancement"><id>VND-3</id><pkglist><collection><package name="tool" epoch="0" version="2" release="1" arch="x86_64"/></collection></pkglist></update>
</updates>"#;
        let empty = b"<updates/>";
        let present: HashSet<Nevra> =
            [Nevra::new("hello", "0", "1", "1", "noarch"), Nevra::new("tool", "0", "2", "1", "x86_64")].into();
        let inputs: Vec<Box<dyn BufRead>> = vec![Box::new(&a[..]), Box::new(&empty[..]), Box::new(&b[..])];
        let (n, out) = merge_updateinfo(inputs, Vec::new(), &present).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(n, 2, "{out}");
        assert!(out.contains("<title>first</title>") && !out.contains("duplicate"), "{out}");
        assert!(out.contains("VND-3") && !out.contains("RHBA-2"), "{out}");
        assert_eq!(out.matches("<updates>").count(), 1);
        assert!(out.trim_end().ends_with("</updates>"), "{out}");

        // A first document with an empty root still gives a valid document.
        let inputs: Vec<Box<dyn BufRead>> = vec![Box::new(&empty[..]), Box::new(&b[..])];
        let (n, out) = merge_updateinfo(inputs, Vec::new(), &present).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(n, 2, "{out}");
        assert!(out.starts_with("<updates>") && out.trim_end().ends_with("</updates>"), "{out}");
    }
}
