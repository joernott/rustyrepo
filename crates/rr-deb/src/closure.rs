//! Dependency closure of APT repositories, like `dose-debcheck` in its
//! simplest form: which `Depends`/`Pre-Depends` of a repository's packages
//! no package of the repository or its lookaside repositories satisfies.
//!
//! Each package is checked on its own architecture: providers are packages
//! of the same architecture, `Architecture: all` and `Multi-Arch: foreign`
//! packages; `name:any` accepts every architecture. Installability (e.g.
//! conflicts) is not checked.

use std::cmp::Ordering;
use std::collections::HashMap;

use serde::Serialize;

use crate::deb822::Paragraph;
use crate::version::compare;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub name: String,
    /// `any` (or `native`) after a colon.
    pub arch_any: bool,
    /// `<<`, `<=`, `=`, `>=`, `>>`.
    pub op: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebPackage {
    pub name: String,
    pub version: String,
    pub arch: String,
    pub multi_arch_foreign: bool,
    /// (name, version of `= version` provides)
    pub provides: Vec<(String, Option<String>)>,
    /// Each entry is a list of alternatives (`a | b`).
    pub depends: Vec<Vec<Relation>>,
}

impl DebPackage {
    /// From a `Packages` paragraph; `None` if it lacks name, version or
    /// architecture.
    pub fn from_paragraph(p: &Paragraph) -> Option<Self> {
        let mut depends = Vec::new();
        for field in ["Pre-Depends", "Depends"] {
            if let Some(v) = p.get(field) {
                depends.extend(parse_relations(v));
            }
        }
        let provides = p
            .get("Provides")
            .map(|v| {
                parse_relations(v)
                    .into_iter()
                    .flatten()
                    .map(|r| (r.name, r.version.filter(|_| r.op.as_deref() == Some("="))))
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            name: p.get("Package")?.trim().to_string(),
            version: p.get("Version")?.trim().to_string(),
            arch: p.get("Architecture")?.trim().to_string(),
            multi_arch_foreign: p.get("Multi-Arch").is_some_and(|m| m.trim() == "foreign"),
            provides,
            depends,
        })
    }

    pub fn id(&self) -> String {
        format!("{}_{}_{}", self.name, self.version, self.arch)
    }
}

/// Parses a relationship field: `a (>= 1) | b:any, c [amd64] <!nocheck>`.
/// Architecture and build-profile restrictions are dropped.
pub fn parse_relations(field: &str) -> Vec<Vec<Relation>> {
    field
        .split(',')
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .map(|g| g.split('|').filter_map(parse_relation).collect::<Vec<_>>())
        .filter(|alts| !alts.is_empty())
        .collect()
}

fn parse_relation(s: &str) -> Option<Relation> {
    let s = s.trim();
    // Drop `[arch]` and `<profile>` restrictions; `<` inside the parentheses
    // is a version operator.
    let s = match (s.find('('), s.find(')')) {
        (Some(_), Some(close)) => &s[..=close],
        _ => s.find(['[', '<']).map_or(s, |i| &s[..i]),
    };
    let (head, ver) = match s.split_once('(') {
        Some((h, rest)) => (h.trim(), Some(rest.trim_end().trim_end_matches(')').trim())),
        None => (s.trim(), None),
    };
    if head.is_empty() {
        return None;
    }
    let (name, qual) = match head.split_once(':') {
        Some((n, q)) => (n, Some(q)),
        None => (head, None),
    };
    let (op, version) = match ver {
        Some(v) => {
            let i = v.find(|c: char| !matches!(c, '<' | '>' | '=')).unwrap_or(v.len());
            let op = match &v[..i] {
                "<" => "<=",
                ">" => ">=",
                o => o,
            };
            (Some(op.to_string()), Some(v[i..].trim().to_string()))
        }
        None => (None, None),
    };
    Some(Relation { name: name.to_string(), arch_any: matches!(qual, Some("any")), op, version })
}

fn version_ok(have: &str, op: &str, want: &str) -> bool {
    let c = compare(have, want);
    match op {
        "<<" => c == Ordering::Less,
        "<=" => c != Ordering::Greater,
        "=" => c == Ordering::Equal,
        ">=" => c != Ordering::Less,
        ">>" => c == Ordering::Greater,
        _ => true,
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Unresolved {
    pub package: String,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct Closure {
    pub checked: u64,
    pub unresolved: Vec<Unresolved>,
}

struct Provider<'a> {
    pkg: &'a DebPackage,
    /// `None`: a real package (its own version); `Some(None)`: an unversioned
    /// virtual provide; `Some(Some(v))`: `Provides: x (= v)`.
    virtual_version: Option<Option<&'a str>>,
}

/// Checks `check` (only the newest version of each name and architecture
/// with `newest`) against `providers`, which should include `check`.
pub fn closure(check: &[DebPackage], providers: &[&DebPackage], newest: bool) -> Closure {
    let mut by_name: HashMap<&str, Vec<Provider<'_>>> = HashMap::new();
    for p in providers {
        by_name.entry(&p.name).or_default().push(Provider { pkg: p, virtual_version: None });
        for (n, v) in &p.provides {
            by_name.entry(n).or_default().push(Provider { pkg: p, virtual_version: Some(v.as_deref()) });
        }
    }
    let mut latest: HashMap<(&str, &str), &DebPackage> = HashMap::new();
    for p in check {
        latest
            .entry((&p.name, &p.arch))
            .and_modify(|q| {
                if compare(&p.version, &q.version) == Ordering::Greater {
                    *q = p;
                }
            })
            .or_insert(p);
    }
    let arch_ok = |me: &DebPackage, r: &Relation, other: &DebPackage| {
        r.arch_any || me.arch == "all" || other.arch == "all" || other.arch == me.arch || other.multi_arch_foreign
    };
    let satisfied = |me: &DebPackage, r: &Relation| {
        by_name.get(r.name.as_str()).is_some_and(|v| {
            v.iter().any(|p| {
                arch_ok(me, r, p.pkg)
                    && match (&r.op, &r.version, p.virtual_version) {
                        (Some(op), Some(want), None) => version_ok(&p.pkg.version, op, want),
                        (Some(op), Some(want), Some(Some(have))) => version_ok(have, op, want),
                        (Some(_), Some(_), Some(None)) => false,
                        _ => true,
                    }
            })
        })
    };
    let mut out = Closure::default();
    for p in check {
        if newest && !latest.get(&(p.name.as_str(), p.arch.as_str())).is_some_and(|q| std::ptr::eq(*q, p)) {
            continue;
        }
        out.checked += 1;
        let missing: Vec<String> = p
            .depends
            .iter()
            .filter(|alts| !alts.iter().any(|r| satisfied(p, r)))
            .map(|alts| alts.iter().map(describe).collect::<Vec<_>>().join(" | "))
            .collect();
        if !missing.is_empty() {
            out.unresolved.push(Unresolved { package: p.id(), missing });
        }
    }
    out.unresolved.sort_by(|a, b| a.package.cmp(&b.package));
    out
}

pub fn describe(r: &Relation) -> String {
    let q = if r.arch_any { ":any" } else { "" };
    match (&r.op, &r.version) {
        (Some(op), Some(v)) => format!("{}{q} ({op} {v})", r.name),
        _ => format!("{}{q}", r.name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(text: &str) -> DebPackage {
        let p = crate::deb822::parse_all(text.as_bytes()).unwrap().remove(0);
        DebPackage::from_paragraph(&p).unwrap()
    }

    #[test]
    fn relations() {
        let r = parse_relations("libc6 (>= 2.34), perl:any | python3 (<< 4) [amd64], foo (> 1) <!nocheck>, ,");
        assert_eq!(r.len(), 3);
        assert_eq!(describe(&r[0][0]), "libc6 (>= 2.34)");
        assert_eq!(r[1].iter().map(describe).collect::<Vec<_>>(), ["perl:any", "python3 (<< 4)"]);
        assert_eq!(describe(&r[2][0]), "foo (>= 1)", "legacy > means >=");
    }

    #[test]
    fn closure_per_architecture() {
        let base = [
            pkg("Package: libc6\nVersion: 2.36-9\nArchitecture: amd64\n"),
            pkg("Package: perl\nVersion: 5.36\nArchitecture: arm64\nMulti-Arch: allowed\n"),
            pkg("Package: awk-impl\nVersion: 1\nArchitecture: amd64\nProvides: awk, mail-transport-agent (= 2.0)\n"),
        ];
        let repo = [
            pkg("Package: app\nVersion: 1.0\nArchitecture: amd64\nDepends: libc6 (>= 2.34), perl:any, awk\n"),
            pkg(
                "Package: tool\nVersion: 1.0\nArchitecture: amd64\nPre-Depends: perl\nDepends: awk (>= 1) | mawk, mail-transport-agent (>= 1.5)\n",
            ),
            pkg("Package: data\nVersion: 1.0\nArchitecture: all\nDepends: libc6, app (= 1.0)\n"),
            pkg("Package: app\nVersion: 0.9\nArchitecture: amd64\nDepends: gone\n"),
        ];
        let providers: Vec<&DebPackage> = base.iter().chain(repo.iter()).collect();
        let c = closure(&repo, &providers, false);
        assert_eq!(c.checked, 4);
        let got: Vec<(&str, Vec<&str>)> =
            c.unresolved.iter().map(|u| (u.package.as_str(), u.missing.iter().map(String::as_str).collect())).collect();
        assert_eq!(
            got,
            [
                ("app_0.9_amd64", vec!["gone"]),
                // perl exists only for arm64 and is not Multi-Arch: foreign; an
                // unversioned virtual package cannot satisfy a versioned dependency.
                ("tool_1.0_amd64", vec!["perl", "awk (>= 1) | mawk"]),
            ]
        );
        let c = closure(&repo, &providers, true);
        assert_eq!(c.checked, 3);
        assert_eq!(c.unresolved.len(), 1);
    }
}
