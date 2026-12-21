//! deb822 paragraphs (`Packages`, `Sources`, `Release`, `control`).
//! Field order and multi-line values are preserved verbatim.

use std::io::BufRead;

use crate::{DebError, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Paragraph {
    /// (name, value). Continuation lines are kept in the value, joined with
    /// `\n` and including their leading space.
    pub fields: Vec<(String, String)>,
}

impl Paragraph {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.fields.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Sets a field, keeping its position if it exists, else appending.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        let value = value.into();
        match self.fields.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(name)) {
            Some(f) => f.1 = value,
            None => self.fields.push((name.to_string(), value)),
        }
    }

    pub fn remove(&mut self, name: &str) -> Option<String> {
        let i = self.fields.iter().position(|(k, _)| k.eq_ignore_ascii_case(name))?;
        Some(self.fields.remove(i).1)
    }

    /// Lines of a multi-line field (first line excluded when empty), trimmed.
    pub fn lines(&self, name: &str) -> Vec<&str> {
        self.get(name).map(|v| v.lines().map(str::trim).filter(|l| !l.is_empty()).collect()).unwrap_or_default()
    }

    pub fn write_to(&self, out: &mut String) {
        for (k, v) in &self.fields {
            out.push_str(k);
            out.push(':');
            if !v.is_empty() && !v.starts_with('\n') {
                out.push(' ');
            }
            out.push_str(v);
            out.push('\n');
        }
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        self.write_to(&mut s);
        s
    }
}

/// Streams paragraphs. Comment lines (`#`) are ignored; PGP armor is not
/// handled here (see `release::cleartext`).
pub fn parse<R: BufRead>(mut r: R, mut f: impl FnMut(Paragraph) -> Result<()>) -> Result<u64> {
    let mut cur = Paragraph::default();
    let mut line = String::new();
    let mut n = 0;
    let mut line_no = 0u64;
    loop {
        line.clear();
        let read = r.read_line(&mut line)?;
        line_no += 1;
        let l = line.trim_end_matches(['\n', '\r']);
        if read == 0 || l.trim().is_empty() {
            if !cur.fields.is_empty() {
                f(std::mem::take(&mut cur))?;
                n += 1;
            }
            if read == 0 {
                return Ok(n);
            }
            continue;
        }
        if l.starts_with('#') {
            continue;
        }
        if l.starts_with([' ', '\t']) {
            let Some(last) = cur.fields.last_mut() else {
                return Err(DebError::Invalid(format!("line {line_no}: continuation line without a field")));
            };
            last.1.push('\n');
            last.1.push_str(l);
            continue;
        }
        let Some((k, v)) = l.split_once(':') else {
            return Err(DebError::Invalid(format!("line {line_no}: expected \"Field: value\"")));
        };
        if k.is_empty() || k.contains(char::is_whitespace) {
            return Err(DebError::Invalid(format!("line {line_no}: invalid field name {k:?}")));
        }
        cur.fields.push((k.to_string(), v.trim_start().to_string()));
    }
}

pub fn parse_all<R: BufRead>(r: R) -> Result<Vec<Paragraph>> {
    let mut v = Vec::new();
    parse(r, |p| {
        v.push(p);
        Ok(())
    })?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let text = "Package: hello\nVersion: 1.0-1\nDescription: greeter\n says hello\n .\n twice\nSHA256:\n abc 12 main/x\n\nPackage: world\nVersion: 2\n";
        let ps = parse_all(text.as_bytes()).unwrap();
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].get("package"), Some("hello"));
        assert_eq!(ps[0].get("Description"), Some("greeter\n says hello\n .\n twice"));
        assert_eq!(ps[0].lines("SHA256"), ["abc 12 main/x"]);
        let mut out = String::new();
        ps[0].write_to(&mut out);
        out.push('\n');
        ps[1].write_to(&mut out);
        assert_eq!(out, text);
        assert!(parse_all(&b" bad\n"[..]).is_err());
        assert!(parse_all(&b"no colon\n"[..]).is_err());
    }
}
