//! Streaming parser for `primary.xml`. Only the fields needed for syncing
//! and filtering are extracted; full metadata handling lives in the
//! prune/generate modules.

use std::io::BufRead;

use quick_xml::Reader;
use quick_xml::events::Event;
use rr_core::{Checksum, ChecksumAlgo, RelPath};

use crate::xml::{attr, attr_qname, local, parse_u64, push_text};
use crate::{Result, RpmError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryPackage {
    pub name: String,
    pub arch: String,
    pub epoch: String,
    pub version: String,
    pub release: String,
    /// The package checksum (the `pkgid` that links primary, filelists and other).
    pub checksum: Checksum,
    pub location: RelPath,
    pub location_base: Option<String>,
    pub size_package: u64,
    pub time_file: u64,
    pub time_build: u64,
    pub source_rpm: Option<String>,
}

impl PrimaryPackage {
    pub fn nevra(&self) -> String {
        if self.epoch.is_empty() || self.epoch == "0" {
            format!("{}-{}-{}.{}", self.name, self.version, self.release, self.arch)
        } else {
            format!("{}-{}:{}-{}.{}", self.name, self.epoch, self.version, self.release, self.arch)
        }
    }
}

#[derive(Default)]
struct Partial {
    name: Option<String>,
    arch: Option<String>,
    epoch: String,
    version: Option<String>,
    release: Option<String>,
    checksum: Option<Checksum>,
    location: Option<String>,
    location_base: Option<String>,
    size_package: Option<u64>,
    time_file: u64,
    time_build: u64,
    source_rpm: Option<String>,
}

/// Calls `f` for every `<package>` in a primary.xml stream.
/// Returns the `packages` count announced in the root element, if any.
pub fn parse<R: BufRead>(r: R, mut f: impl FnMut(PrimaryPackage) -> Result<()>) -> Result<Option<u64>> {
    let mut reader = Reader::from_reader(r);
    let mut buf = Vec::new();
    let mut announced = None;
    let mut cur: Option<Partial> = None;
    let mut depth_in_pkg = 0usize;
    let mut text = String::new();
    let mut checksum_algo: Option<ChecksumAlgo> = None;
    let mut path: Vec<Vec<u8>> = Vec::new();
    loop {
        let ev = reader.read_event_into(&mut buf)?;
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let name = local(e);
                let empty = matches!(ev, Event::Empty(_));
                match name.as_slice() {
                    b"metadata" => {
                        announced = attr(e, "packages")?.map(|v| parse_u64(&v, "packages")).transpose()?;
                    }
                    b"package" if cur.is_none() => {
                        let t = attr(e, "type")?;
                        if t.as_deref().is_some_and(|t| t != "rpm") {
                            return Err(RpmError::Invalid(format!("unsupported package type {t:?}")));
                        }
                        cur = Some(Partial::default());
                        depth_in_pkg = 0;
                    }
                    _ if cur.is_some() && depth_in_pkg == 1 => {
                        let p = cur.as_mut().unwrap();
                        match name.as_slice() {
                            b"version" => {
                                p.epoch = attr(e, "epoch")?.unwrap_or_default();
                                p.version = attr(e, "ver")?;
                                p.release = attr(e, "rel")?;
                            }
                            b"checksum" => {
                                checksum_algo = Some(
                                    attr(e, "type")?
                                        .ok_or_else(|| RpmError::Invalid("checksum without type".into()))?
                                        .parse()?,
                                );
                            }
                            b"location" => {
                                p.location = attr(e, "href")?;
                                p.location_base = attr_qname(e, "xml:base")?;
                            }
                            b"size" => {
                                p.size_package = attr(e, "package")?.map(|v| parse_u64(&v, "size")).transpose()?;
                            }
                            b"time" => {
                                p.time_file = attr(e, "file")?.map(|v| parse_u64(&v, "time")).transpose()?.unwrap_or(0);
                                p.time_build =
                                    attr(e, "build")?.map(|v| parse_u64(&v, "time")).transpose()?.unwrap_or(0);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                if !empty {
                    if cur.is_some() {
                        depth_in_pkg += 1;
                    }
                    path.push(name);
                    text.clear();
                }
            }
            Event::End(e) => {
                let name = e.local_name().as_ref().as_bytes().to_vec();
                path.pop();
                if cur.is_some() {
                    depth_in_pkg = depth_in_pkg.saturating_sub(1);
                    let t = std::mem::take(&mut text);
                    match name.as_slice() {
                        b"package" if depth_in_pkg == 0 => {
                            f(finish(cur.take().unwrap())?)?;
                        }
                        b"name" if depth_in_pkg == 1 => cur.as_mut().unwrap().name = Some(t.trim().to_string()),
                        b"arch" if depth_in_pkg == 1 => cur.as_mut().unwrap().arch = Some(t.trim().to_string()),
                        b"checksum" if depth_in_pkg == 1 => {
                            let algo = checksum_algo.take().ok_or_else(|| RpmError::Invalid("checksum".into()))?;
                            cur.as_mut().unwrap().checksum = Some(Checksum::new(algo, &t)?);
                        }
                        b"sourcerpm" => {
                            let t = t.trim();
                            if !t.is_empty() {
                                cur.as_mut().unwrap().source_rpm = Some(t.to_string());
                            }
                        }
                        _ => {}
                    }
                }
            }
            Event::Eof => break,
            ev => {
                if cur.is_some() {
                    push_text(&mut text, ev)?;
                }
            }
        }
        buf.clear();
    }
    Ok(announced)
}

fn finish(p: Partial) -> Result<PrimaryPackage> {
    let name = p.name.ok_or_else(|| RpmError::Invalid("package without name".into()))?;
    let missing = |what: &str| RpmError::Invalid(format!("package {name}: missing {what}"));
    Ok(PrimaryPackage {
        arch: p.arch.ok_or_else(|| missing("arch"))?,
        version: p.version.ok_or_else(|| missing("version"))?,
        release: p.release.ok_or_else(|| missing("release"))?,
        checksum: p.checksum.ok_or_else(|| missing("checksum"))?,
        location: RelPath::new(&p.location.ok_or_else(|| missing("location"))?)?,
        size_package: p.size_package.ok_or_else(|| missing("size"))?,
        epoch: p.epoch,
        location_base: p.location_base,
        time_file: p.time_file,
        time_build: p.time_build,
        source_rpm: p.source_rpm,
        name,
    })
}

/// Collects all packages (convenience for tests and small repos).
pub fn parse_all<R: BufRead>(r: R) -> Result<Vec<PrimaryPackage>> {
    let mut v = Vec::new();
    let announced = parse(r, |p| {
        v.push(p);
        Ok(())
    })?;
    if let Some(n) = announced
        && n != v.len() as u64
    {
        return Err(RpmError::Invalid(format!("primary announces {n} packages but lists {}", v.len())));
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compress::{Compression, decoder};
    use crate::repomd::RepoMd;

    #[test]
    fn parses_fixture_primary() {
        let root = rr_testkit::fixture("rpm/v1");
        let md = RepoMd::parse_bytes(&std::fs::read(root.join("repodata/repomd.xml")).unwrap()).unwrap();
        let p = md.primary().unwrap();
        let f = std::fs::File::open(p.location.under(&root)).unwrap();
        let pkgs = parse_all(decoder(f, Compression::from_path(p.location.as_str())).unwrap()).unwrap();
        let mut names: Vec<_> = pkgs.iter().map(PrimaryPackage::nevra).collect();
        names.sort();
        assert_eq!(
            names,
            [
                "foo-1.0-1.aarch64",
                "hello-1.0-1.noarch",
                "hello-1.1-1.noarch",
                "secret-tool-3.0-1.x86_64",
                "world-2.0-1.noarch"
            ]
        );
        for p in &pkgs {
            let file = p.location.under(&root);
            let data = std::fs::read(&file).unwrap();
            assert_eq!(data.len() as u64, p.size_package);
            assert_eq!(Checksum::of(p.checksum.algo, &data), p.checksum, "{}", p.nevra());
            assert!(p.source_rpm.as_deref().unwrap().ends_with(".src.rpm"));
        }
    }

    #[test]
    fn handles_entities_and_epochs() {
        let x = br#"<metadata xmlns="http://linux.duke.edu/metadata/common" xmlns:rpm="http://linux.duke.edu/metadata/rpm" packages="1">
<package type="rpm"><name>a&amp;b</name><arch>x86_64</arch><version epoch="2" ver="1.0" rel="3.el9"/>
<checksum type="sha256" pkgid="YES">ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad</checksum>
<summary>s</summary><description><![CDATA[<raw>]]></description>
<size package="10" installed="20" archive="30"/><location href="Packages/a.rpm"/>
<format><rpm:sourcerpm>a-1.0-3.el9.src.rpm</rpm:sourcerpm><rpm:provides><rpm:entry name="a"/></rpm:provides>
<file>/usr/bin/a</file></format></package></metadata>"#;
        let pkgs = parse_all(&x[..]).unwrap();
        assert_eq!(pkgs[0].name, "a&b");
        assert_eq!(pkgs[0].nevra(), "a&b-2:1.0-3.el9.x86_64");
        let wrong_count = String::from_utf8_lossy(x).replace("packages=\"1\"", "packages=\"2\"");
        assert!(parse_all(wrong_count.as_bytes()).is_err());
    }
}
