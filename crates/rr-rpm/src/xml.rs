//! Small helpers on top of quick-xml.

use std::borrow::Cow;

use quick_xml::events::{BytesStart, Event};

use crate::{Result, RpmError};

/// Value of an attribute (unescaped), matched on the local name.
pub fn attr(e: &BytesStart<'_>, name: &str) -> Result<Option<String>> {
    for a in e.attributes() {
        let a = a?;
        if a.key.local_name().as_ref() == name {
            return Ok(Some(
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map_err(|e| RpmError::Xml(e.to_string()))?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}

/// Value of an attribute matched on the full (prefixed) name, e.g. `xml:base`.
pub fn attr_qname(e: &BytesStart<'_>, name: &str) -> Result<Option<String>> {
    for a in e.attributes() {
        let a = a?;
        if a.key.as_ref() == name {
            return Ok(Some(
                a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map_err(|e| RpmError::Xml(e.to_string()))?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}

/// Appends the text content of an event (text, CDATA, entity reference).
/// Returns false for other events.
pub fn push_text(out: &mut String, ev: &Event<'_>) -> Result<bool> {
    match ev {
        Event::Text(t) => out.push_str(&t.xml10_content()),
        Event::CData(c) => out.push_str(&c.xml10_content()),
        Event::GeneralRef(r) => {
            let raw = format!("&{};", r.xml10_content());
            let s: Cow<'_, str> =
                quick_xml::escape::unescape(&raw).map_err(|e| RpmError::Xml(format!("entity {raw}: {e}")))?;
            out.push_str(&s);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn local(e: &BytesStart<'_>) -> Vec<u8> {
    e.local_name().as_ref().as_bytes().to_vec()
}

pub fn parse_u64(s: &str, what: &str) -> Result<u64> {
    s.trim().parse().map_err(|_| RpmError::Invalid(format!("{what}: not a number: {s:?}")))
}
