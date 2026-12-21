//! `repodata/repomd.xml`

use std::io::BufRead;

use quick_xml::Reader;
use quick_xml::events::Event;
use rr_core::{Checksum, ChecksumAlgo, RelPath};

use crate::xml::{attr, attr_qname, local, parse_u64, push_text};
use crate::{Result, RpmError};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoMd {
    pub revision: Option<String>,
    /// `<tags>` children as (element name, cpeid attribute, text).
    pub tags: Vec<(String, Option<String>, String)>,
    pub data: Vec<RepoMdData>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoMdData {
    pub data_type: String,
    pub checksum: Checksum,
    pub open_checksum: Option<Checksum>,
    pub header_checksum: Option<Checksum>,
    pub location: RelPath,
    /// `xml:base` of the location (another server). Not supported for syncing.
    pub location_base: Option<String>,
    pub timestamp: Option<u64>,
    pub size: Option<u64>,
    pub open_size: Option<u64>,
    pub header_size: Option<u64>,
    pub database_version: Option<u64>,
}

impl RepoMd {
    pub fn parse(r: impl BufRead) -> Result<Self> {
        let mut reader = Reader::from_reader(r);
        let mut buf = Vec::new();
        let mut md = RepoMd::default();
        let mut cur: Option<PartialData> = None;
        let mut stack: Vec<Vec<u8>> = Vec::new();
        let mut text = String::new();
        let mut cur_algo: Option<ChecksumAlgo> = None;
        let mut tag_cpeid: Option<String> = None;
        let mut saw_root = false;
        loop {
            let ev = reader.read_event_into(&mut buf)?;
            match &ev {
                Event::Start(e) | Event::Empty(e) => {
                    let name = local(e);
                    let is_empty = matches!(ev, Event::Empty(_));
                    match name.as_slice() {
                        b"repomd" => saw_root = true,
                        b"data" => {
                            let t = attr(e, "type")?.ok_or_else(|| RpmError::Invalid("data without type".into()))?;
                            cur = Some(PartialData::new(t));
                        }
                        b"location" => {
                            if let Some(d) = &mut cur {
                                d.location = attr(e, "href")?;
                                d.location_base = attr_qname(e, "xml:base")?;
                            }
                        }
                        b"checksum" | b"open-checksum" | b"header-checksum" => {
                            let t =
                                attr(e, "type")?.ok_or_else(|| RpmError::Invalid("checksum without type".into()))?;
                            cur_algo = Some(t.parse()?);
                        }
                        _ => {
                            if stack.last().map(Vec::as_slice) == Some(b"tags") {
                                tag_cpeid = attr(e, "cpeid")?;
                            }
                        }
                    }
                    if !is_empty {
                        stack.push(name);
                        text.clear();
                    }
                }
                Event::End(e) => {
                    let name = e.local_name().as_ref().as_bytes().to_vec();
                    stack.pop();
                    let parent = stack.last().map(Vec::as_slice);
                    let t = std::mem::take(&mut text);
                    if parent == Some(b"tags") {
                        md.tags.push((
                            String::from_utf8_lossy(&name).into_owned(),
                            tag_cpeid.take(),
                            t.trim().to_string(),
                        ));
                        continue;
                    }
                    match (name.as_slice(), &mut cur) {
                        (b"revision", None) => md.revision = Some(t.trim().to_string()),
                        (b"data", Some(_)) => md.data.push(cur.take().unwrap().finish()?),
                        (b"checksum", Some(d)) => d.checksum = Some(Checksum::new(cur_algo.take().unwrap(), &t)?),
                        (b"open-checksum", Some(d)) => {
                            d.open_checksum = Some(Checksum::new(cur_algo.take().unwrap(), &t)?)
                        }
                        (b"header-checksum", Some(d)) => {
                            d.header_checksum = Some(Checksum::new(cur_algo.take().unwrap(), &t)?)
                        }
                        (b"timestamp", Some(d)) => d.timestamp = Some(parse_u64(&t, "timestamp")?),
                        (b"size", Some(d)) => d.size = Some(parse_u64(&t, "size")?),
                        (b"open-size", Some(d)) => d.open_size = Some(parse_u64(&t, "open-size")?),
                        (b"header-size", Some(d)) => d.header_size = Some(parse_u64(&t, "header-size")?),
                        (b"database_version", Some(d)) => d.database_version = Some(parse_u64(&t, "database_version")?),
                        _ => {}
                    }
                }
                Event::Eof => break,
                ev => {
                    push_text(&mut text, ev)?;
                }
            }
            buf.clear();
        }
        if !saw_root {
            return Err(RpmError::Invalid("not a repomd.xml document".into()));
        }
        Ok(md)
    }

    pub fn parse_bytes(data: &[u8]) -> Result<Self> {
        Self::parse(data)
    }

    pub fn get(&self, data_type: &str) -> Option<&RepoMdData> {
        self.data.iter().find(|d| d.data_type == data_type)
    }

    /// Serialises in the layout createrepo_c uses.
    pub fn to_xml(&self) -> String {
        use quick_xml::escape::escape;
        use std::fmt::Write;
        let mut s = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<repomd xmlns=\"http://linux.duke.edu/metadata/repo\" xmlns:rpm=\"http://linux.duke.edu/metadata/rpm\">\n",
        );
        if let Some(r) = &self.revision {
            let _ = writeln!(s, "  <revision>{}</revision>", escape(r.as_str()));
        }
        if !self.tags.is_empty() {
            s.push_str("  <tags>\n");
            for (name, cpeid, text) in &self.tags {
                match cpeid {
                    Some(c) => {
                        let _ = writeln!(
                            s,
                            "    <{name} cpeid=\"{}\">{}</{name}>",
                            escape(c.as_str()),
                            escape(text.as_str())
                        );
                    }
                    None => {
                        let _ = writeln!(s, "    <{name}>{}</{name}>", escape(text.as_str()));
                    }
                }
            }
            s.push_str("  </tags>\n");
        }
        for d in &self.data {
            let _ = writeln!(s, "  <data type=\"{}\">", escape(d.data_type.as_str()));
            let _ = writeln!(s, "    <checksum type=\"{}\">{}</checksum>", d.checksum.algo.name(), d.checksum.value);
            if let Some(c) = &d.open_checksum {
                let _ = writeln!(s, "    <open-checksum type=\"{}\">{}</open-checksum>", c.algo.name(), c.value);
            }
            if let Some(c) = &d.header_checksum {
                let _ = writeln!(s, "    <header-checksum type=\"{}\">{}</header-checksum>", c.algo.name(), c.value);
            }
            let _ = writeln!(s, "    <location href=\"{}\"/>", escape(d.location.as_str()));
            for (tag, v) in [
                ("timestamp", d.timestamp),
                ("size", d.size),
                ("open-size", d.open_size),
                ("header-size", d.header_size),
                ("database_version", d.database_version),
            ] {
                if let Some(v) = v {
                    let _ = writeln!(s, "    <{tag}>{v}</{tag}>");
                }
            }
            s.push_str("  </data>\n");
        }
        s.push_str("</repomd>\n");
        s
    }

    /// The best parseable variant of the primary metadata (not zchunk).
    pub fn primary(&self) -> Option<&RepoMdData> {
        self.get("primary").or_else(|| self.get("primary_zck"))
    }
}

struct PartialData {
    data_type: String,
    checksum: Option<Checksum>,
    open_checksum: Option<Checksum>,
    header_checksum: Option<Checksum>,
    location: Option<String>,
    location_base: Option<String>,
    timestamp: Option<u64>,
    size: Option<u64>,
    open_size: Option<u64>,
    header_size: Option<u64>,
    database_version: Option<u64>,
}

impl PartialData {
    fn new(data_type: String) -> Self {
        Self {
            data_type,
            checksum: None,
            open_checksum: None,
            header_checksum: None,
            location: None,
            location_base: None,
            timestamp: None,
            size: None,
            open_size: None,
            header_size: None,
            database_version: None,
        }
    }

    fn finish(self) -> Result<RepoMdData> {
        let what = self.data_type.clone();
        Ok(RepoMdData {
            checksum: self.checksum.ok_or_else(|| RpmError::Invalid(format!("data {what} has no checksum")))?,
            location: RelPath::new(
                &self.location.ok_or_else(|| RpmError::Invalid(format!("data {what} has no location")))?,
            )?,
            data_type: self.data_type,
            open_checksum: self.open_checksum,
            header_checksum: self.header_checksum,
            location_base: self.location_base,
            timestamp: self.timestamp,
            size: self.size,
            open_size: self.open_size,
            header_size: self.header_size,
            database_version: self.database_version,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture() {
        let data = std::fs::read(rr_testkit::fixture("rpm/v1/repodata/repomd.xml")).unwrap();
        let md = RepoMd::parse_bytes(&data).unwrap();
        assert_eq!(md.revision.as_deref(), Some("1"));
        let types: Vec<_> = md.data.iter().map(|d| d.data_type.as_str()).collect();
        assert_eq!(types, ["primary", "filelists", "other", "group", "updateinfo"]);
        let p = md.primary().unwrap();
        assert!(p.location.as_str().starts_with("repodata/") && p.location.as_str().ends_with("-primary.xml.gz"));
        assert_eq!(p.checksum.algo, ChecksumAlgo::Sha256);
        assert!(p.open_checksum.is_some() && p.size.is_some() && p.open_size.is_some());
        let again = RepoMd::parse_bytes(md.to_xml().as_bytes()).unwrap();
        assert_eq!(again, md);
    }

    #[test]
    fn rejects_traversal_and_garbage() {
        let bad = br#"<repomd><data type="primary"><checksum type="sha256">0000000000000000000000000000000000000000000000000000000000000000</checksum><location href="../../etc/passwd"/></data></repomd>"#;
        assert!(RepoMd::parse_bytes(bad).is_err());
        assert!(RepoMd::parse_bytes(b"<html>nope</html>").is_err());
    }

    #[test]
    fn parses_tags_and_xml_base() {
        let x = br#"<?xml version="1.0"?>
<repomd xmlns="http://linux.duke.edu/metadata/repo" xmlns:rpm="http://linux.duke.edu/metadata/rpm">
  <revision>1700000000</revision>
  <tags><content>binary-x86_64</content><distro cpeid="cpe:/o:rocky:rocky:9">Rocky 9</distro></tags>
  <data type="primary_db">
    <checksum type="sha">da39a3ee5e6b4b0d3255bfef95601890afd80709</checksum>
    <location xml:base="https://other.example/" href="repodata/x-primary.sqlite.bz2"/>
    <database_version>10</database_version>
  </data>
</repomd>"#;
        let md = RepoMd::parse_bytes(x).unwrap();
        assert_eq!(md.tags.len(), 2);
        assert_eq!(md.tags[1], ("distro".into(), Some("cpe:/o:rocky:rocky:9".into()), "Rocky 9".into()));
        let d = &md.data[0];
        assert_eq!(d.checksum.algo, ChecksumAlgo::Sha1);
        assert_eq!(d.location_base.as_deref(), Some("https://other.example/"));
        assert_eq!(d.database_version, Some(10));
    }
}
