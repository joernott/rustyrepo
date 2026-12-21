//! Record-level XML rewriting: the document is streamed, and each child of
//! the root element (a `<package>`, an `<update>`) is materialised as a
//! small tree that a callback may inspect, change or drop.

use std::io::{BufRead, Write};

use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};

use crate::{Result, RpmError};

#[derive(Debug, Clone)]
pub enum Node {
    Elem(Elem),
    Other(Event<'static>),
}

#[derive(Debug, Clone)]
pub struct Elem {
    pub start: BytesStart<'static>,
    pub children: Vec<Node>,
    pub empty: bool,
}

impl Elem {
    pub fn name(&self) -> String {
        self.start.local_name().as_ref().as_bytes().iter().map(|&b| b as char).collect()
    }

    pub fn attr(&self, name: &str) -> Option<String> {
        crate::xml::attr(&self.start, name).ok().flatten()
    }

    pub fn elems(&self) -> impl Iterator<Item = &Elem> {
        self.children.iter().filter_map(|n| if let Node::Elem(e) = n { Some(e) } else { None })
    }

    pub fn elems_mut(&mut self) -> impl Iterator<Item = &mut Elem> {
        self.children.iter_mut().filter_map(|n| if let Node::Elem(e) = n { Some(e) } else { None })
    }

    pub fn child(&self, name: &str) -> Option<&Elem> {
        self.elems().find(|e| e.name() == name)
    }

    /// Unescaped text content of direct children.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for n in &self.children {
            if let Node::Other(ev) = n {
                let _ = crate::xml::push_text(&mut s, ev);
            }
        }
        s
    }

    /// Removes child elements for which `keep` returns false.
    pub fn retain_elems(&mut self, mut keep: impl FnMut(&mut Elem) -> bool) {
        self.children.retain_mut(|n| match n {
            Node::Elem(e) => keep(e),
            Node::Other(_) => true,
        });
    }

    pub fn write<W: Write>(&self, w: &mut Writer<W>) -> Result<()> {
        if self.empty {
            w.write_event(Event::Empty(self.start.borrow()))?;
            return Ok(());
        }
        w.write_event(Event::Start(self.start.borrow()))?;
        for c in &self.children {
            match c {
                Node::Elem(e) => e.write(w)?,
                Node::Other(ev) => w.write_event(ev.borrow())?,
            }
        }
        w.write_event(Event::End(BytesEnd::new(self.start.name().as_ref().to_string())))?;
        Ok(())
    }
}

fn read_elem<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>, start: BytesStart<'static>) -> Result<Elem> {
    let mut stack = vec![Elem { start, children: Vec::new(), empty: false }];
    loop {
        buf.clear();
        let ev = reader.read_event_into(buf)?.into_owned();
        match ev {
            Event::Start(s) => stack.push(Elem { start: s, children: Vec::new(), empty: false }),
            Event::Empty(s) => stack.last_mut().unwrap().children.push(Node::Elem(Elem {
                start: s,
                children: Vec::new(),
                empty: true,
            })),
            Event::End(_) => {
                let done = stack.pop().unwrap();
                match stack.last_mut() {
                    Some(parent) => parent.children.push(Node::Elem(done)),
                    None => return Ok(done),
                }
            }
            Event::Eof => return Err(RpmError::Invalid("unexpected end of XML document".into())),
            other => stack.last_mut().unwrap().children.push(Node::Other(other)),
        }
    }
}

/// Streams `r` to `w`. `root` may rewrite the root start tag; `record` is
/// called for each child element of the root and returns whether to keep it.
/// Whitespace between records is normalised to one newline. Returns the
/// number of records kept.
pub fn rewrite_records<R: BufRead, W: Write>(
    r: R,
    w: W,
    mut root: impl FnMut(&mut BytesStart<'static>),
    mut record: impl FnMut(&mut Elem) -> Result<bool>,
) -> Result<(u64, W)> {
    let mut reader = Reader::from_reader(r);
    let mut writer = Writer::new(w);
    let mut buf = Vec::new();
    let mut depth = 0usize;
    let mut kept = 0u64;
    loop {
        buf.clear();
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match ev {
            Event::Start(mut s) if depth == 0 => {
                root(&mut s);
                writer.write_event(Event::Start(s))?;
                writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                depth = 1;
            }
            Event::Empty(mut s) if depth == 0 => {
                root(&mut s);
                writer.write_event(Event::Empty(s))?;
            }
            Event::Start(s) => {
                let mut e = read_elem(&mut reader, &mut buf, s)?;
                if record(&mut e)? {
                    e.write(&mut writer)?;
                    writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                    kept += 1;
                }
            }
            Event::Empty(s) => {
                let mut e = Elem { start: s, children: Vec::new(), empty: true };
                if record(&mut e)? {
                    e.write(&mut writer)?;
                    writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                    kept += 1;
                }
            }
            Event::End(e) => {
                writer.write_event(Event::End(e))?;
                writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                depth = 0;
            }
            Event::Text(t) if depth == 1 && t.as_ref().trim_ascii().is_empty() => {}
            Event::Text(t) if depth == 0 && t.as_ref().trim_ascii().is_empty() => {}
            Event::Decl(d) => {
                writer.write_event(Event::Decl(d))?;
                writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
            }
            Event::Eof => break,
            other => writer.write_event(other)?,
        }
    }
    Ok((kept, writer.into_inner()))
}

/// Like [`rewrite_records`] over several documents: the prolog and root start
/// tag come from the first document, the records from all of them in order.
pub fn merge_records<'a, W: Write>(
    inputs: Vec<Box<dyn BufRead + 'a>>,
    w: W,
    mut record: impl FnMut(&mut Elem) -> Result<bool>,
) -> Result<(u64, W)> {
    let mut writer = Writer::new(w);
    let mut root: Option<BytesStart<'static>> = None;
    let mut kept = 0u64;
    for (i, r) in inputs.into_iter().enumerate() {
        let first = i == 0;
        let mut reader = Reader::from_reader(r);
        let mut buf = Vec::new();
        let mut depth = 0usize;
        loop {
            buf.clear();
            let ev = reader.read_event_into(&mut buf)?.into_owned();
            match ev {
                Event::Start(s) if depth == 0 => {
                    if first {
                        writer.write_event(Event::Start(s.borrow()))?;
                        writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                        root = Some(s);
                    }
                    depth = 1;
                }
                // An empty root (`<updates/>`): no records.
                Event::Empty(s) if depth == 0 => {
                    if first {
                        writer.write_event(Event::Start(s.borrow()))?;
                        writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                        root = Some(s);
                    }
                }
                Event::Start(s) => {
                    let mut e = read_elem(&mut reader, &mut buf, s)?;
                    if record(&mut e)? {
                        e.write(&mut writer)?;
                        writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                        kept += 1;
                    }
                }
                Event::Empty(s) => {
                    let mut e = Elem { start: s, children: Vec::new(), empty: true };
                    if record(&mut e)? {
                        e.write(&mut writer)?;
                        writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                        kept += 1;
                    }
                }
                Event::End(_) => depth = 0,
                Event::Eof => break,
                Event::Text(t) if t.as_ref().trim_ascii().is_empty() => {}
                // Declaration, doctype and comments outside the root: first document only.
                other if depth == 0 => {
                    if first {
                        writer.write_event(other)?;
                        writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
                    }
                }
                other => writer.write_event(other)?,
            }
        }
    }
    let root = root.ok_or_else(|| RpmError::Invalid("no XML document to merge".into()))?;
    writer.write_event(Event::End(BytesEnd::new(root.name().as_ref().to_string())))?;
    writer.write_event(Event::Text(BytesText::from_escaped("\n")))?;
    Ok((kept, writer.into_inner()))
}

/// All records (children of the root) of a document, in memory; for small
/// documents such as comps.
pub fn read_records<R: BufRead>(r: R) -> Result<Vec<Elem>> {
    let mut out = Vec::new();
    merge_records(vec![Box::new(r)], std::io::sink(), |e| {
        out.push(e.clone());
        Ok(false)
    })?;
    Ok(out)
}

/// Returns a copy of `s` with attribute `name` set to `value`.
pub fn set_attr(s: &BytesStart<'_>, name: &str, value: &str) -> BytesStart<'static> {
    let mut out = BytesStart::new(s.name().as_ref().to_string());
    let mut found = false;
    for a in s.attributes().flatten() {
        if a.key.as_ref() == name {
            out.push_attribute((name, value));
            found = true;
        } else {
            out.push_attribute(a);
        }
    }
    if !found {
        out.push_attribute((name, value));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_records_verbatim() {
        let x = r#"<?xml version="1.0" encoding="UTF-8"?>
<metadata xmlns="http://linux.duke.edu/metadata/common" packages="3">
<package type="rpm"><name>a</name><summary>A &amp; B &lt;x&gt;</summary><x/></package>
<package type="rpm"><name>b</name></package>
  <package type="rpm"><name>c</name><![CDATA[raw <stuff>]]></package>
</metadata>
"#;
        let (kept, out) = rewrite_records(
            x.as_bytes(),
            Vec::new(),
            |s| *s = set_attr(s, "packages", "2"),
            |e| Ok(e.child("name").unwrap().text() != "b"),
        )
        .unwrap();
        assert_eq!(kept, 2);
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            out,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<metadata xmlns="http://linux.duke.edu/metadata/common" packages="2">
<package type="rpm"><name>a</name><summary>A &amp; B &lt;x&gt;</summary><x/></package>
<package type="rpm"><name>c</name><![CDATA[raw <stuff>]]></package>
</metadata>
"#
        );
        // The summary text unescapes correctly.
        rewrite_records(
            out.as_bytes(),
            Vec::new(),
            |_| {},
            |e| {
                if e.child("name").unwrap().text() == "a" {
                    assert_eq!(e.child("summary").unwrap().text(), "A & B <x>");
                }
                Ok(true)
            },
        )
        .unwrap();
    }
}
