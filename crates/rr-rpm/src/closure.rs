//! Dependency closure of rpm-md repositories, like `dnf repoclosure`:
//! which requirements of a repository's packages no package of the
//! repository or of its lookaside repositories provides.
//!
//! Version ranges overlap as in rpm's `rpmdsCompare`; an unversioned
//! provide satisfies every version. Rich (boolean) dependencies are
//! evaluated conservatively: `A if B` needs A only when B is available.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io::BufRead;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::Serialize;

use crate::header::Dep;
use crate::vercmp::evr_cmp;
use crate::xml::{attr, local, push_text};
use crate::{Result, RpmError};

/// A package with what the closure check needs from primary.xml.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DepPackage {
    pub name: String,
    pub arch: String,
    pub epoch: String,
    pub version: String,
    pub release: String,
    pub provides: Vec<Dep>,
    pub requires: Vec<Dep>,
    /// The files primary.xml lists (binaries and /etc; the rest is in filelists).
    pub files: Vec<String>,
}

impl DepPackage {
    pub fn nevra(&self) -> String {
        if self.epoch.is_empty() || self.epoch == "0" {
            format!("{}-{}-{}.{}", self.name, self.version, self.release, self.arch)
        } else {
            format!("{}-{}:{}-{}.{}", self.name, self.epoch, self.version, self.release, self.arch)
        }
    }

    fn is_source(&self) -> bool {
        self.arch == "src" || self.arch == "nosrc"
    }
}

/// Calls `f` for every package of a primary.xml stream, with its provides,
/// requires and files.
pub fn parse_primary<R: BufRead>(r: R, mut f: impl FnMut(DepPackage) -> Result<()>) -> Result<()> {
    let mut reader = Reader::from_reader(r);
    let mut buf = Vec::new();
    let mut path: Vec<Vec<u8>> = Vec::new();
    let mut cur: Option<DepPackage> = None;
    let mut text = String::new();
    loop {
        let ev = reader.read_event_into(&mut buf)?;
        match &ev {
            Event::Start(e) | Event::Empty(e) => {
                let name = local(e);
                let parent = path.last().map(Vec::as_slice);
                match (name.as_slice(), parent) {
                    (b"package", _) if cur.is_none() => cur = Some(DepPackage::default()),
                    (b"version", Some(b"package")) => {
                        if let Some(p) = cur.as_mut() {
                            p.epoch = attr(e, "epoch")?.unwrap_or_default();
                            p.version = attr(e, "ver")?.unwrap_or_default();
                            p.release = attr(e, "rel")?.unwrap_or_default();
                        }
                    }
                    (b"entry", Some(section @ (b"provides" | b"requires"))) => {
                        let requires = section == b"requires";
                        if let Some(p) = cur.as_mut() {
                            let d = Dep {
                                name: attr(e, "name")?.ok_or_else(|| RpmError::Invalid("entry without name".into()))?,
                                flags: attr(e, "flags")?,
                                epoch: attr(e, "epoch")?,
                                ver: attr(e, "ver")?,
                                rel: attr(e, "rel")?,
                                pre: false,
                            };
                            if requires { p.requires.push(d) } else { p.provides.push(d) }
                        }
                    }
                    _ => {}
                }
                if matches!(ev, Event::Start(_)) {
                    path.push(name);
                    text.clear();
                }
            }
            Event::End(_) => {
                let name = path.pop().unwrap_or_default();
                let parent = path.last().map(Vec::as_slice);
                let t = std::mem::take(&mut text);
                if let Some(p) = cur.as_mut() {
                    match (name.as_slice(), parent) {
                        (b"name", Some(b"package")) => p.name = t.trim().to_string(),
                        (b"arch", Some(b"package")) => p.arch = t.trim().to_string(),
                        (b"file", Some(b"format")) => p.files.push(t),
                        (b"package", _) => {
                            let p = cur.take().unwrap_or_default();
                            if p.name.is_empty() {
                                return Err(RpmError::Invalid("package without name".into()));
                            }
                            f(p)?;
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
    Ok(())
}

/// Which of `wanted` a filelists.xml stream lists.
pub fn find_files<R: BufRead>(r: R, wanted: &HashSet<String>) -> Result<HashSet<String>> {
    let mut found = HashSet::new();
    if wanted.is_empty() {
        return Ok(found);
    }
    let mut reader = Reader::from_reader(r);
    let mut buf = Vec::new();
    let mut in_file = false;
    let mut text = String::new();
    loop {
        let ev = reader.read_event_into(&mut buf)?;
        match &ev {
            Event::Start(e) if local(e) == b"file" => {
                in_file = true;
                text.clear();
            }
            Event::End(e) if e.local_name().as_ref() == "file" => {
                in_file = false;
                if wanted.contains(&text) {
                    found.insert(std::mem::take(&mut text));
                }
            }
            Event::Eof => break,
            ev if in_file => {
                push_text(&mut text, ev)?;
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(found)
}

/// A package with requirements nothing provides.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Unresolved {
    pub package: String,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Closure {
    /// Packages checked.
    pub checked: u64,
    pub unresolved: Vec<Unresolved>,
}

/// Version range of a provide or requirement.
struct Range<'a> {
    flags: u8,
    evr: (&'a str, &'a str, &'a str),
}

const LT: u8 = 1;
const GT: u8 = 2;
const EQ: u8 = 4;

fn flag_bits(flags: Option<&str>) -> u8 {
    match flags {
        Some("EQ") => EQ,
        Some("LT") => LT,
        Some("GT") => GT,
        Some("LE") => LT | EQ,
        Some("GE") => GT | EQ,
        _ => 0,
    }
}

impl<'a> Range<'a> {
    fn of(d: &'a Dep) -> Self {
        let e = d.epoch.as_deref().filter(|e| !e.is_empty()).unwrap_or("0");
        Self {
            flags: flag_bits(d.flags.as_deref()),
            evr: (e, d.ver.as_deref().unwrap_or(""), d.rel.as_deref().unwrap_or("")),
        }
    }

    /// rpmdsCompare: do the two ranges have a version in common?
    fn overlaps(&self, other: &Range<'_>) -> bool {
        if self.flags == 0 || other.flags == 0 || self.evr.1.is_empty() || other.evr.1.is_empty() {
            return true;
        }
        // A side without release matches every release.
        let (ra, rb) =
            if self.evr.2.is_empty() || other.evr.2.is_empty() { ("", "") } else { (self.evr.2, other.evr.2) };
        let sense = evr_cmp((self.evr.0, self.evr.1, ra), (other.evr.0, other.evr.1, rb));
        match sense {
            Ordering::Less => self.flags & GT != 0 || other.flags & LT != 0,
            Ordering::Greater => self.flags & LT != 0 || other.flags & GT != 0,
            Ordering::Equal => {
                (self.flags & EQ != 0 && other.flags & EQ != 0)
                    || (self.flags & LT != 0 && other.flags & LT != 0)
                    || (self.flags & GT != 0 && other.flags & GT != 0)
            }
        }
    }
}

/// Everything the providers offer.
pub struct Provided<'a> {
    by_name: HashMap<&'a str, Vec<Range<'a>>>,
    files: HashSet<&'a str>,
}

impl<'a> Provided<'a> {
    /// `extra_files` are paths found in filelists.xml (see [`missing_files`]).
    pub fn new(providers: &[&'a DepPackage], extra_files: &'a HashSet<String>) -> Self {
        let mut by_name: HashMap<&str, Vec<Range<'_>>> = HashMap::new();
        let mut files: HashSet<&str> = extra_files.iter().map(String::as_str).collect();
        for p in providers.iter().filter(|p| !p.is_source()) {
            // Every package provides itself, even if the metadata omits it.
            let e = if p.epoch.is_empty() { "0" } else { p.epoch.as_str() };
            by_name.entry(&p.name).or_default().push(Range { flags: EQ, evr: (e, &p.version, &p.release) });
            for d in &p.provides {
                by_name.entry(&d.name).or_default().push(Range::of(d));
            }
            files.extend(p.files.iter().map(String::as_str));
        }
        Self { by_name, files }
    }

    fn simple(&self, d: &Dep) -> bool {
        if d.name.starts_with("rpmlib(") {
            return true;
        }
        if d.name.starts_with('/') && self.files.contains(d.name.as_str()) {
            return true;
        }
        let want = Range::of(d);
        self.by_name.get(d.name.as_str()).is_some_and(|v| v.iter().any(|p| p.overlaps(&want)))
    }

    /// Is the requirement satisfied?
    pub fn satisfies(&self, d: &Dep) -> bool {
        if d.name.starts_with('(') {
            return match rich::parse(&d.name) {
                Some(expr) => expr.eval(&|dep| self.simple(dep)),
                None => true, // Unparseable: do not report what we cannot judge.
            };
        }
        self.simple(d)
    }
}

/// File requirements of `check` that no provider lists in primary.xml:
/// look these up in the providers' filelists.xml.
pub fn missing_files(check: &[DepPackage], providers: &[&DepPackage]) -> HashSet<String> {
    let none = HashSet::new();
    let provided = Provided::new(providers, &none);
    check
        .iter()
        .filter(|p| !p.is_source())
        .flat_map(|p| p.requires.iter())
        .filter(|d| d.name.starts_with('/') && !provided.satisfies(d))
        .map(|d| d.name.clone())
        .collect()
}

/// Checks the requirements of every package in `check` (only the newest of
/// each name and architecture with `newest`) against `providers`, which
/// should include `check` itself.
pub fn closure(
    check: &[DepPackage],
    providers: &[&DepPackage],
    extra_files: &HashSet<String>,
    newest: bool,
) -> Closure {
    let provided = Provided::new(providers, extra_files);
    let mut latest: HashMap<(&str, &str), &DepPackage> = HashMap::new();
    if newest {
        for p in check {
            let e = |p: &DepPackage| p.epoch.clone();
            latest
                .entry((&p.name, &p.arch))
                .and_modify(|q| {
                    let (eq, ep) = (e(q), e(p));
                    if evr_cmp((&ep, &p.version, &p.release), (&eq, &q.version, &q.release)) == Ordering::Greater {
                        *q = p;
                    }
                })
                .or_insert(p);
        }
    }
    let mut out = Closure::default();
    for p in check.iter().filter(|p| !p.is_source()) {
        if newest && !latest.get(&(p.name.as_str(), p.arch.as_str())).is_some_and(|q| std::ptr::eq(*q, p)) {
            continue;
        }
        out.checked += 1;
        let mut missing: Vec<String> = p.requires.iter().filter(|d| !provided.satisfies(d)).map(describe).collect();
        if !missing.is_empty() {
            missing.sort();
            missing.dedup();
            out.unresolved.push(Unresolved { package: p.nevra(), missing });
        }
    }
    out.unresolved.sort_by(|a, b| a.package.cmp(&b.package));
    out
}

/// `name >= epoch:version-release` as rpm prints it.
pub fn describe(d: &Dep) -> String {
    // `(foo)` is just `foo`.
    if d.name.starts_with('(')
        && let Some(rich::Expr::Dep(inner)) = rich::parse(&d.name)
    {
        return describe(&inner);
    }
    let op = match d.flags.as_deref() {
        Some("EQ") => "=",
        Some("LT") => "<",
        Some("GT") => ">",
        Some("LE") => "<=",
        Some("GE") => ">=",
        _ => return d.name.clone(),
    };
    let mut v = String::new();
    if let Some(e) = d.epoch.as_deref().filter(|e| !e.is_empty() && *e != "0") {
        v.push_str(e);
        v.push(':');
    }
    v.push_str(d.ver.as_deref().unwrap_or(""));
    if let Some(r) = d.rel.as_deref().filter(|r| !r.is_empty()) {
        v.push('-');
        v.push_str(r);
    }
    format!("{} {op} {v}", d.name)
}

/// Rich (boolean) dependencies: `(a >= 1 or (b if c))`.
mod rich {
    use crate::header::{Dep, split_evr};

    pub enum Expr {
        Dep(Dep),
        Op(String, Vec<Expr>),
    }

    impl Expr {
        pub fn eval(&self, simple: &dyn Fn(&Dep) -> bool) -> bool {
            match self {
                Self::Dep(d) => simple(d),
                Self::Op(op, args) => {
                    let s = |i: usize| args.get(i).is_some_and(|a| a.eval(simple));
                    match op.as_str() {
                        "and" | "with" => args.iter().all(|a| a.eval(simple)),
                        "or" => args.iter().any(|a| a.eval(simple)),
                        // A if B [else C]: A is needed only when B is available.
                        "if" => {
                            if s(1) {
                                s(0)
                            } else {
                                args.len() < 3 || s(2)
                            }
                        }
                        // A unless B [else C]
                        "unless" => {
                            if s(1) {
                                args.len() < 3 || s(2)
                            } else {
                                s(0)
                            }
                        }
                        "without" => s(0),
                        _ => true,
                    }
                }
            }
        }
    }

    /// Splits into `(`, `)` and words. A `(` right after a name character
    /// belongs to the name (`python3dist(foo)`, `libc.so.6()(64bit)`) up to
    /// its matching `)`.
    fn tokens(s: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut name_depth = 0usize;
        for c in s.chars() {
            match c {
                '(' if !cur.is_empty() || name_depth > 0 => {
                    name_depth += 1;
                    cur.push(c);
                }
                ')' if name_depth > 0 => {
                    name_depth -= 1;
                    cur.push(c);
                }
                '(' | ')' => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                    out.push(c.to_string());
                }
                c if c.is_whitespace() && name_depth == 0 => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    const OPS: [&str; 7] = ["and", "or", "if", "unless", "else", "with", "without"];

    pub fn parse(s: &str) -> Option<Expr> {
        let t = tokens(s);
        let mut pos = 0;
        let e = group(&t, &mut pos, 0)?;
        (pos == t.len()).then_some(e)
    }

    fn group(t: &[String], pos: &mut usize, depth: usize) -> Option<Expr> {
        if depth > 32 || t.get(*pos)? != "(" {
            return None;
        }
        *pos += 1;
        let mut args = vec![operand(t, pos, depth)?];
        let mut op: Option<String> = None;
        while t.get(*pos)? != ")" {
            let o = t.get(*pos)?.clone();
            if !OPS.contains(&o.as_str()) {
                return None;
            }
            *pos += 1;
            match (&op, o.as_str()) {
                (None, _) => op = Some(o),
                (Some(cur), "else") if cur == "if" || cur == "unless" => {}
                (Some(cur), o) if cur == o && matches!(o, "and" | "or" | "with") => {}
                _ => return None,
            }
            args.push(operand(t, pos, depth)?);
        }
        *pos += 1;
        Some(match op {
            None => args.pop()?,
            Some(op) => Expr::Op(op, args),
        })
    }

    fn operand(t: &[String], pos: &mut usize, depth: usize) -> Option<Expr> {
        if t.get(*pos)? == "(" {
            return group(t, pos, depth + 1);
        }
        let name = t.get(*pos)?.clone();
        if OPS.contains(&name.as_str()) || name == ")" {
            return None;
        }
        *pos += 1;
        let flags = match t.get(*pos).map(String::as_str) {
            Some("=") | Some("==") => Some("EQ"),
            Some("<") => Some("LT"),
            Some(">") => Some("GT"),
            Some("<=") | Some("=<") => Some("LE"),
            Some(">=") | Some("=>") => Some("GE"),
            _ => None,
        };
        let mut d = Dep { name, ..Default::default() };
        if let Some(f) = flags {
            *pos += 1;
            let (e, v, r) = split_evr(t.get(*pos)?);
            *pos += 1;
            d.flags = Some(f.to_string());
            d.epoch = e;
            d.ver = v;
            d.rel = r;
        }
        Some(Expr::Dep(d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dep(s: &str) -> Dep {
        if s.starts_with('(') {
            return Dep { name: s.trim().into(), ..Default::default() };
        }
        let mut it = s.split_whitespace();
        let name = it.next().unwrap().to_string();
        let mut d = Dep { name, ..Default::default() };
        if let (Some(op), Some(v)) = (it.next(), it.next()) {
            d.flags = Some(
                match op {
                    "=" => "EQ",
                    "<" => "LT",
                    ">" => "GT",
                    "<=" => "LE",
                    ">=" => "GE",
                    _ => unreachable!(),
                }
                .into(),
            );
            let (e, v, r) = crate::header::split_evr(v);
            (d.epoch, d.ver, d.rel) = (e, v, r);
        }
        d
    }

    fn pkg(nevr: &str, provides: &[&str], requires: &[&str], files: &[&str]) -> DepPackage {
        let (name, rest) = nevr.split_once(' ').unwrap();
        let (e, v, r) = crate::header::split_evr(rest);
        DepPackage {
            name: name.into(),
            arch: "x86_64".into(),
            epoch: e.unwrap_or_default(),
            version: v.unwrap_or_default(),
            release: r.unwrap_or_default(),
            provides: provides.iter().map(|s| dep(s)).collect(),
            requires: requires.iter().map(|s| dep(s)).collect(),
            files: files.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn ranges() {
        let r = |p: &str, q: &str| {
            let (a, b) = (dep(&format!("x {p}")), dep(&format!("x {q}")));
            Range::of(&a).overlaps(&Range::of(&b))
        };
        assert!(r("= 1.0-1", ">= 1.0"));
        assert!(r("= 1.0-1", "= 1.0"), "a requirement without release matches every release");
        assert!(!r("= 1.0-1", "> 1.0-1"));
        assert!(r("= 1.0-2", "> 1.0-1"));
        assert!(!r("= 1.0-1", "< 1.0-1"));
        assert!(r("= 1:0.5-1", ">= 2.0"), "epoch wins");
        assert!(!r("= 0.9-1", ">= 1.0"));
        assert!(r(">= 2.0", "<= 3.0"));
        assert!(!r("< 2.0", "> 3.0"));
    }

    #[test]
    fn closure_with_lookaside_files_and_rich_deps() {
        let base = [pkg("glibc 2.34-1", &["libc.so.6()(64bit)"], &[], &["/usr/sbin/ldconfig"])];
        let repo = vec![
            pkg(
                "app 1.0-1",
                &[],
                &["libc.so.6()(64bit)", "lib >= 2.0", "/usr/sbin/ldconfig", "rpmlib(PayloadIsZstd) <= 5.4.18-1"],
                &[],
            ),
            pkg("lib 2.1-1", &["lib = 2.1-1"], &["/usr/share/lib/data", "(lib-lang if langpacks) "], &[]),
            pkg("old 1.0-1", &[], &["gone"], &[]),
            pkg("old 2.0-1", &[], &[], &[]),
            pkg("plugin 1.0-1", &[], &["(app or other)", "(missing-a and lib)", "app > 1:0"], &[]),
        ];
        let lookaside: Vec<&DepPackage> = base.iter().chain(repo.iter()).collect();

        // Without lookaside, glibc is missing.
        let own: Vec<&DepPackage> = repo.iter().collect();
        let c = closure(&repo, &own, &HashSet::new(), false);
        assert_eq!(c.checked, 5);
        let app = c.unresolved.iter().find(|u| u.package == "app-1.0-1.x86_64").unwrap();
        assert_eq!(app.missing, ["/usr/sbin/ldconfig", "libc.so.6()(64bit)"]);

        // /usr/share/lib/data is not in primary: it is looked up in filelists.
        let want = missing_files(&repo, &lookaside);
        assert_eq!(want, HashSet::from(["/usr/share/lib/data".to_string()]));
        let found = HashSet::from(["/usr/share/lib/data".to_string()]);
        let c = closure(&repo, &lookaside, &found, false);
        let names: Vec<(&str, Vec<&str>)> =
            c.unresolved.iter().map(|u| (u.package.as_str(), u.missing.iter().map(String::as_str).collect())).collect();
        assert_eq!(
            names,
            [("old-1.0-1.x86_64", vec!["gone"]), ("plugin-1.0-1.x86_64", vec!["(missing-a and lib)", "app > 1:0"]),]
        );
        // --newest skips the old version.
        let c = closure(&repo, &lookaside, &found, true);
        assert_eq!(c.checked, 4);
        assert!(!c.unresolved.iter().any(|u| u.package.starts_with("old-")));
    }

    #[test]
    fn rich_expressions() {
        let have = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
            move |d: &Dep| names.contains(&d.name)
        };
        let eval = |s: &str, names: &[&str]| rich::parse(s).unwrap().eval(&have(names));
        assert!(eval("(a or b)", &["b"]));
        assert!(!eval("(a and b)", &["b"]));
        assert!(eval("(a and b and c)", &["a", "b", "c"]));
        assert!(eval("(a if b)", &[]));
        assert!(!eval("(a if b)", &["b"]));
        assert!(eval("(a if b else c)", &["c"]));
        assert!(eval("(a unless b)", &["b"]));
        assert!(eval("((a >= 1.0 with a < 2.0) or (c if d))", &["a"]));
        assert!(rich::parse("(a and b or c)").is_none(), "mixed operators need parentheses");
        // Names with parentheses.
        let pysocks =
            "((python3.9dist(pysocks) < 1.5.7 or python3.9dist(pysocks) > 1.5.7) with python3.9dist(pysocks) >= 1.5.6)";
        assert!(!eval(pysocks, &[]));
        assert!(eval(pysocks, &["python3.9dist(pysocks)"]));
        assert!(eval("(libc.so.6()(64bit) or b)", &["libc.so.6()(64bit)"]));
        assert!(!eval("(libc.so.6()(64bit) or b)", &["libc.so.6"]));
        assert!(rich::parse("(a and").is_none());
        assert!(rich::parse(&format!("{}a{}", "(".repeat(100), ")".repeat(100))).is_none());
    }

    #[test]
    fn parses_primary_with_dependencies() {
        let xml = r#"<?xml version="1.0"?>
<metadata xmlns="http://linux.duke.edu/metadata/common" xmlns:rpm="http://linux.duke.edu/metadata/rpm" packages="1">
<package type="rpm"><name>hello</name><arch>noarch</arch><version epoch="0" ver="1.0" rel="1"/>
<checksum type="sha256" pkgid="YES">00</checksum><location href="hello.rpm"/>
<format><rpm:license>MIT</rpm:license>
<rpm:provides><rpm:entry name="hello" flags="EQ" epoch="0" ver="1.0" rel="1"/></rpm:provides>
<rpm:requires><rpm:entry name="world" flags="GE" epoch="0" ver="2.0"/><rpm:entry name="/bin/sh" pre="1"/></rpm:requires>
<file>/usr/bin/hello</file></format></package></metadata>"#;
        let mut v = Vec::new();
        parse_primary(xml.as_bytes(), |p| {
            v.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(v.len(), 1);
        let p = &v[0];
        assert_eq!(p.nevra(), "hello-1.0-1.noarch");
        assert_eq!(p.provides.len(), 1);
        assert_eq!(p.requires.iter().map(describe).collect::<Vec<_>>(), ["world >= 2.0", "/bin/sh"]);
        assert_eq!(p.files, ["/usr/bin/hello"]);

        let fl = r#"<filelists><package pkgid="x" name="hello" arch="noarch"><version epoch="0" ver="1" rel="1"/>
<file>/usr/share/a</file><file type="dir">/usr/share</file></package></filelists>"#;
        let want = HashSet::from(["/usr/share/a".to_string(), "/nope".to_string()]);
        assert_eq!(find_files(fl.as_bytes(), &want).unwrap(), HashSet::from(["/usr/share/a".to_string()]));
    }
}
