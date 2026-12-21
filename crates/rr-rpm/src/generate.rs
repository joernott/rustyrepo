//! Generating `primary.xml`, `filelists.xml` and `other.xml` from package
//! headers, in the layout createrepo_c writes.

use std::fmt::Write as _;
use std::io::Write;

use rr_core::Checksum;

use crate::header::{Dep, FileKind, PackageMeta};

/// A package as placed in a repository.
#[derive(Debug, Clone)]
pub struct RepoPackage {
    pub meta: PackageMeta,
    pub checksum: Checksum,
    pub size: u64,
    pub time_file: u64,
    pub location: String,
}

/// Number of changelog entries kept in other.xml (createrepo_c default).
pub const CHANGELOG_LIMIT: usize = 10;

/// Escapes text for XML and drops characters XML 1.0 cannot represent.
pub fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

/// createrepo's rule for files listed in primary.xml.
pub fn is_primary_file(path: &str) -> bool {
    path.starts_with("/etc/") || path.contains("bin/") || path == "/usr/lib/sendmail"
}

fn version_tag(m: &PackageMeta) -> String {
    format!("<version epoch=\"{}\" ver=\"{}\" rel=\"{}\"/>", m.epoch, esc(&m.version), esc(&m.release))
}

fn file_line(s: &mut String, indent: &str, path: &str, kind: FileKind) {
    match kind {
        FileKind::File => {
            let _ = writeln!(s, "{indent}<file>{}</file>", esc(path));
        }
        FileKind::Dir => {
            let _ = writeln!(s, "{indent}<file type=\"dir\">{}</file>", esc(path));
        }
        FileKind::Ghost => {
            let _ = writeln!(s, "{indent}<file type=\"ghost\">{}</file>", esc(path));
        }
    }
}

fn deps(s: &mut String, tag: &str, list: &[Dep]) {
    if list.is_empty() {
        return;
    }
    let _ = writeln!(s, "      <rpm:{tag}>");
    for d in list {
        let _ = write!(s, "        <rpm:entry name=\"{}\"", esc(&d.name));
        if let Some(f) = &d.flags {
            let _ = write!(s, " flags=\"{f}\"");
        }
        for (k, v) in [("epoch", &d.epoch), ("ver", &d.ver), ("rel", &d.rel)] {
            if let Some(v) = v {
                let _ = write!(s, " {k}=\"{}\"", esc(v));
            }
        }
        if d.pre {
            s.push_str(" pre=\"1\"");
        }
        s.push_str("/>\n");
    }
    let _ = writeln!(s, "      </rpm:{tag}>");
}

pub fn primary_package(p: &RepoPackage) -> String {
    let m = &p.meta;
    let mut s = String::with_capacity(4096);
    s.push_str("<package type=\"rpm\">\n");
    let _ = writeln!(s, "  <name>{}</name>", esc(&m.name));
    let _ = writeln!(s, "  <arch>{}</arch>", esc(&m.arch));
    let _ = writeln!(s, "  {}", version_tag(m));
    let _ =
        writeln!(s, "  <checksum type=\"{}\" pkgid=\"YES\">{}</checksum>", p.checksum.algo.name(), p.checksum.value);
    let _ = writeln!(s, "  <summary>{}</summary>", esc(&m.summary));
    let _ = writeln!(s, "  <description>{}</description>", esc(&m.description));
    let _ = writeln!(s, "  <packager>{}</packager>", esc(&m.packager));
    let _ = writeln!(s, "  <url>{}</url>", esc(&m.url));
    let _ = writeln!(s, "  <time file=\"{}\" build=\"{}\"/>", p.time_file, m.time_build);
    let _ = writeln!(
        s,
        "  <size package=\"{}\" installed=\"{}\" archive=\"{}\"/>",
        p.size, m.size_installed, m.size_archive
    );
    let _ = writeln!(s, "  <location href=\"{}\"/>", esc(&p.location));
    s.push_str("  <format>\n");
    let _ = writeln!(s, "    <rpm:license>{}</rpm:license>", esc(&m.license));
    let _ = writeln!(s, "    <rpm:vendor>{}</rpm:vendor>", esc(&m.vendor));
    let _ = writeln!(s, "    <rpm:group>{}</rpm:group>", esc(&m.group));
    let _ = writeln!(s, "    <rpm:buildhost>{}</rpm:buildhost>", esc(&m.buildhost));
    let _ = writeln!(s, "    <rpm:sourcerpm>{}</rpm:sourcerpm>", esc(&m.sourcerpm));
    let _ = writeln!(s, "    <rpm:header-range start=\"{}\" end=\"{}\"/>", m.header_start, m.header_end);
    deps(&mut s, "provides", &m.provides);
    deps(&mut s, "requires", &m.requires);
    deps(&mut s, "conflicts", &m.conflicts);
    deps(&mut s, "obsoletes", &m.obsoletes);
    deps(&mut s, "suggests", &m.suggests);
    deps(&mut s, "enhances", &m.enhances);
    deps(&mut s, "recommends", &m.recommends);
    deps(&mut s, "supplements", &m.supplements);
    for f in m.files.iter().filter(|f| is_primary_file(&f.path)) {
        file_line(&mut s, "    ", &f.path, f.kind);
    }
    s.push_str("  </format>\n</package>\n");
    s
}

pub fn filelists_package(p: &RepoPackage) -> String {
    let m = &p.meta;
    let mut s = String::with_capacity(256 + m.files.len() * 48);
    let _ = writeln!(s, "<package pkgid=\"{}\" name=\"{}\" arch=\"{}\">", p.checksum.value, esc(&m.name), esc(&m.arch));
    let _ = writeln!(s, "  {}", version_tag(m));
    for f in &m.files {
        file_line(&mut s, "  ", &f.path, f.kind);
    }
    s.push_str("</package>\n");
    s
}

pub fn other_package(p: &RepoPackage) -> String {
    let m = &p.meta;
    let mut s = String::with_capacity(512);
    let _ = writeln!(s, "<package pkgid=\"{}\" name=\"{}\" arch=\"{}\">", p.checksum.value, esc(&m.name), esc(&m.arch));
    let _ = writeln!(s, "  {}", version_tag(m));
    // Oldest of the kept entries first, as createrepo_c writes them; equal
    // timestamps are made unique by adding a second.
    let n = m.changelogs.len().min(CHANGELOG_LIMIT);
    let (mut prev, mut last) = (None, 0u64);
    for c in m.changelogs[..n].iter().rev() {
        let date = if prev == Some(c.date) { last + 1 } else { c.date };
        prev = Some(c.date);
        last = date;
        let _ = writeln!(s, "  <changelog author=\"{}\" date=\"{date}\">{}</changelog>", esc(&c.author), esc(&c.text));
    }
    s.push_str("</package>\n");
    s
}

const DECL: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";

pub fn write_primary(w: &mut dyn Write, pkgs: &[&RepoPackage]) -> std::io::Result<()> {
    writeln!(
        w,
        "{DECL}<metadata xmlns=\"http://linux.duke.edu/metadata/common\" xmlns:rpm=\"http://linux.duke.edu/metadata/rpm\" packages=\"{}\">",
        pkgs.len()
    )?;
    for p in pkgs {
        w.write_all(primary_package(p).as_bytes())?;
    }
    w.write_all(b"</metadata>\n")
}

pub fn write_filelists(w: &mut dyn Write, pkgs: &[&RepoPackage]) -> std::io::Result<()> {
    writeln!(w, "{DECL}<filelists xmlns=\"http://linux.duke.edu/metadata/filelists\" packages=\"{}\">", pkgs.len())?;
    for p in pkgs {
        w.write_all(filelists_package(p).as_bytes())?;
    }
    w.write_all(b"</filelists>\n")
}

pub fn write_other(w: &mut dyn Write, pkgs: &[&RepoPackage]) -> std::io::Result<()> {
    writeln!(w, "{DECL}<otherdata xmlns=\"http://linux.duke.edu/metadata/other\" packages=\"{}\">", pkgs.len())?;
    for p in pkgs {
        w.write_all(other_package(p).as_bytes())?;
    }
    w.write_all(b"</otherdata>\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rr_core::ChecksumAlgo;

    #[test]
    fn generated_primary_parses_and_matches_fixture() {
        let dir = rr_testkit::fixture("rpm/v2/Packages");
        let mut pkgs = Vec::new();
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        names.sort();
        for n in names {
            let data = std::fs::read(dir.join(&n)).unwrap();
            pkgs.push(RepoPackage {
                meta: crate::header::read_package(&data[..]).unwrap(),
                checksum: Checksum::of(ChecksumAlgo::Sha256, &data),
                size: data.len() as u64,
                time_file: 1,
                location: format!("Packages/{}", n.to_string_lossy()),
            });
        }
        let refs: Vec<_> = pkgs.iter().collect();
        let mut out = Vec::new();
        write_primary(&mut out, &refs).unwrap();
        let parsed = crate::primary::parse_all(&out[..]).unwrap();
        assert_eq!(parsed.len(), 7);

        // Same package data as createrepo_c produced for the fixture.
        let md = crate::repomd::RepoMd::parse_bytes(
            &std::fs::read(rr_testkit::fixture("rpm/v2/repodata/repomd.xml")).unwrap(),
        )
        .unwrap();
        let loc = md.get("primary").unwrap().location.clone();
        let f = std::fs::File::open(rr_testkit::fixture("rpm/v2").join(loc.as_str())).unwrap();
        let theirs =
            crate::primary::parse_all(crate::compress::decoder(f, crate::compress::Compression::Xz).unwrap()).unwrap();
        for t in &theirs {
            let ours = parsed.iter().find(|p| p.location == t.location).unwrap();
            assert_eq!(ours.checksum, t.checksum);
            assert_eq!(ours.nevra(), t.nevra());
            assert_eq!(ours.size_package, t.size_package);
            assert_eq!(ours.time_build, t.time_build);
            assert_eq!(ours.source_rpm, t.source_rpm);
        }
        assert!(esc("a\u{1}b<").ends_with("ab&lt;"));
    }
}
