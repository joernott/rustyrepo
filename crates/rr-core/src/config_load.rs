//! Loading the configuration from a directory of YAML files, or from one
//! YAML or TOML file.
//!
//! A directory is what configuration management (Puppet, Ansible) wants:
//! every `*.yaml`/`*.yml` file in it is read in the order of the file names
//! and merged into one document. Mappings merge key by key, anything else
//! (scalars, lists) is replaced by the later file.
//!
//! Besides the daemon settings ([`Config`]) the document may declare
//! `remotes`, `repositories` and `signing_keys`. Each is a mapping from the
//! name to the definition (or a list of definitions with a `name`), so that
//! one file per remote or repository works.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::config::{Config, ConfigError};
use crate::model::ApplyFile;

/// Top-level keys that hold named definitions: (canonical key, alias).
const COLLECTIONS: [(&str, &str); 3] =
    [("remotes", "remote"), ("repositories", "repository"), ("signing_keys", "signing_key")];

/// The configuration as loaded from disk.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub config: Config,
    /// Declared remotes, repositories and signing keys.
    pub declared: ApplyFile,
    /// The files that were read, in merge order.
    pub files: Vec<PathBuf>,
}

fn invalid(path: &Path, msg: impl Into<String>) -> ConfigError {
    ConfigError::Invalid { path: path.into(), msg: msg.into() }
}

/// The files a configuration path stands for: the path itself, or the YAML
/// files of a directory in the order of their names.
pub fn config_files(path: &Path) -> Result<Vec<PathBuf>, ConfigError> {
    let read = |source| ConfigError::Read { path: path.into(), source };
    if !std::fs::metadata(path).map_err(read)?.is_dir() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut files = Vec::new();
    for e in std::fs::read_dir(path).map_err(read)? {
        let p = e.map_err(read)?.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let yaml = matches!(p.extension().and_then(|x| x.to_str()), Some("yaml" | "yml"));
        // Editors and package managers leave `.x.yaml.swp`, `x.yaml.dpkg-old`
        // and the like; hidden files are skipped too.
        if yaml && !name.starts_with('.') && p.is_file() {
            files.push(p);
        }
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(files)
}

/// Parses one file into a JSON tree with the named collections normalised
/// to mappings under their canonical key.
fn read_file(path: &Path) -> Result<Value, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read { path: path.into(), source })?;
    parse_text(path, &text)
}

fn parse_text(path: &Path, text: &str) -> Result<Value, ConfigError> {
    let toml = path.extension().and_then(|x| x.to_str()) == Some("toml");
    let v: Value = if toml {
        toml::from_str(text).map_err(|e| invalid(path, e.to_string()))?
    } else if text.trim().is_empty() {
        Value::Null
    } else {
        serde_saphyr::from_str(text).map_err(|e| invalid(path, e.to_string()))?
    };
    let mut map = match v {
        Value::Null => Map::new(),
        Value::Object(m) => m,
        _ => return Err(invalid(path, "the top level must be a mapping")),
    };
    for (key, alias) in COLLECTIONS {
        let mut merged = Map::new();
        for k in [alias, key] {
            let Some(v) = map.remove(k) else { continue };
            for (name, def) in named(path, k, v)? {
                if merged.insert(name.clone(), def).is_some() {
                    return Err(invalid(path, format!("{k}: {name} is defined twice")));
                }
            }
        }
        if !merged.is_empty() {
            map.insert(key.to_string(), Value::Object(merged));
        }
    }
    Ok(Value::Object(map))
}

/// A collection as (name, definition) pairs; accepts a mapping by name or a
/// list of definitions that carry their `name`.
fn named(path: &Path, key: &str, v: Value) -> Result<Vec<(String, Value)>, ConfigError> {
    let mut out = Vec::new();
    match v {
        Value::Null => {}
        Value::Object(m) => {
            for (name, def) in m {
                let mut def = match def {
                    Value::Object(d) => d,
                    Value::Null => Map::new(),
                    _ => return Err(invalid(path, format!("{key}.{name}: expected a mapping"))),
                };
                match def.get("name") {
                    None => {
                        def.insert("name".into(), Value::String(name.clone()));
                    }
                    Some(Value::String(n)) if *n == name => {}
                    Some(other) => {
                        return Err(invalid(path, format!("{key}.{name}: name {other} differs from the key")));
                    }
                }
                out.push((name, Value::Object(def)));
            }
        }
        Value::Array(items) => {
            for (i, def) in items.into_iter().enumerate() {
                let name = def.get("name").and_then(Value::as_str).map(str::to_string);
                let Some(name) = name else {
                    return Err(invalid(path, format!("{key}[{i}]: expected a mapping with a name")));
                };
                out.push((name, def));
            }
        }
        _ => return Err(invalid(path, format!("{key}: expected a mapping from names to definitions"))),
    }
    Ok(out)
}

/// Merges `over` into `base`: mappings key by key, everything else replaced.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(slot) => merge(slot, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (slot, v) => *slot = v,
    }
}

/// Whether a file sets the value at `path` (or a parent that replaces it).
fn defines(v: &Value, path: &[String]) -> bool {
    let mut cur = v;
    for seg in path {
        match cur {
            Value::Object(m) => match m.get(seg) {
                Some(next) => cur = next,
                None => return false,
            },
            // A scalar or list here replaced everything below it.
            _ => return true,
        }
    }
    true
}

struct Sources {
    root: PathBuf,
    files: Vec<(PathBuf, Value)>,
}

impl Sources {
    /// The error for a value at `path`, naming the file that set it last.
    fn error(&self, path: &[String], msg: &str) -> ConfigError {
        let at = path.join(".");
        // A missing field is reported at its parent; a file that defines
        // only the parent is still the best place to look.
        let file = (0..=path.len())
            .rev()
            .filter(|n| *n > 0 || path.is_empty())
            .find_map(|n| self.files.iter().rev().find(|(_, v)| defines(v, &path[..n])).map(|(p, _)| p.clone()))
            .unwrap_or_else(|| self.root.clone());
        let msg = if at.is_empty() { msg.to_string() } else { format!("{at}: {msg}") };
        ConfigError::Invalid { path: file, msg }
    }

    fn typed<T: DeserializeOwned>(&self, prefix: &[&str], v: Value) -> Result<T, ConfigError> {
        serde_path_to_error::deserialize(v).map_err(|e| {
            let mut path: Vec<String> = prefix.iter().map(|s| s.to_string()).collect();
            let inner = e.path().to_string();
            if inner != "." {
                path.extend(inner.split('.').map(|s| s.split('[').next().unwrap_or(s).to_string()));
            }
            self.error(&path, &e.inner().to_string())
        })
    }
}

/// Loads a directory of YAML files or a single YAML/TOML file.
pub fn load(path: &Path) -> Result<Loaded, ConfigError> {
    let mut sources = Sources { root: path.to_path_buf(), files: Vec::new() };
    for f in config_files(path)? {
        let v = read_file(&f)?;
        sources.files.push((f, v));
    }
    build(sources)
}

/// Like [`load`], from texts (tests, and documents sent to the API). The
/// names decide the format: `.toml` is TOML, everything else YAML.
pub fn load_texts(docs: &[(&str, &str)]) -> Result<Loaded, ConfigError> {
    let mut sources = Sources { root: PathBuf::from("<input>"), files: Vec::new() };
    for (name, text) in docs {
        let p = PathBuf::from(name);
        let v = parse_text(&p, text)?;
        sources.files.push((p, v));
    }
    build(sources)
}

fn build(sources: Sources) -> Result<Loaded, ConfigError> {
    let mut merged = Value::Object(Map::new());
    for (_, v) in &sources.files {
        merge(&mut merged, v.clone());
    }
    let Value::Object(mut top) = merged else { unreachable!("merging mappings yields a mapping") };

    let mut declared = ApplyFile::default();
    for (key, _) in COLLECTIONS {
        let Some(Value::Object(items)) = top.remove(key) else { continue };
        for (name, def) in items {
            let at = [key, name.as_str()];
            match key {
                "remotes" => declared.remotes.push(sources.typed(&at, def)?),
                "repositories" => declared.repositories.push(sources.typed(&at, def)?),
                _ => declared.signing_keys.push(sources.typed(&at, def)?),
            }
        }
    }
    let config: Config = sources.typed(&[], Value::Object(top))?;
    config.validate().map_err(|msg| ConfigError::Invalid { path: sources.root.clone(), msg })?;
    declared.validate().map_err(|msg| ConfigError::Invalid { path: sources.root.clone(), msg })?;
    Ok(Loaded { config, declared, files: sources.files.into_iter().map(|(p, _)| p).collect() })
}

/// Renders the daemon settings and declarations as one YAML document, the
/// way a configuration file would be written (collections by name).
pub fn to_yaml(config: Option<&Config>, declared: &ApplyFile) -> Result<String, String> {
    let mut top = match config {
        Some(c) => match serde_json::to_value(c).map_err(|e| e.to_string())? {
            Value::Object(m) => m,
            _ => Map::new(),
        },
        None => Map::new(),
    };
    let Value::Object(decl) = serde_json::to_value(declared).map_err(|e| e.to_string())? else {
        return Err("declarations do not serialise to a mapping".into());
    };
    for (key, alias) in COLLECTIONS {
        let Some(Value::Array(items)) = decl.get(alias) else { continue };
        let mut by_name = Map::new();
        for item in items {
            let Value::Object(mut def) = item.clone() else { continue };
            let Some(Value::String(name)) = def.remove("name") else { continue };
            by_name.insert(name, Value::Object(def));
        }
        top.insert(key.to_string(), Value::Object(by_name));
    }
    serde_saphyr::to_string(&Value::Object(top)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LogFormat;

    #[test]
    fn merges_files_in_name_order() {
        let d = tempfile::tempdir().unwrap();
        let w = |n: &str, t: &str| std::fs::write(d.path().join(n), t).unwrap();
        w(
            "10-base.yaml",
            "data_dir: /srv/rr\nlog:\n  level: debug\n  format: text\nauth:\n  root:\n    allow: [10.0.0.0/8]\n",
        );
        w("20-site.yml", "log:\n  level: warn\nauth:\n  root:\n    allow: [192.0.2.0/24]\n  session_idle: 2h\n");
        // Not YAML, hidden, or a directory: ignored.
        w("30-old.yaml.dpkg-old", "data_dir: /wrong\n");
        w(".40-hidden.yaml", "data_dir: /wrong\n");
        w("README", "data_dir: /wrong\n");
        std::fs::create_dir(d.path().join("50-dir.yaml")).unwrap();
        w("05-empty.yaml", "# nothing yet\n");

        let l = load(d.path()).unwrap();
        assert_eq!(l.files.len(), 3);
        assert_eq!(l.config.data_dir, PathBuf::from("/srv/rr"));
        assert_eq!(l.config.log.level, "warn", "later file wins");
        assert_eq!(l.config.log.format, LogFormat::Text, "other keys of the mapping stay");
        assert_eq!(l.config.auth.root.allow, ["192.0.2.0/24"], "lists are replaced, not appended");
        assert_eq!(l.config.auth.session_idle, "2h");
        assert_eq!(l.config.content.listen.port(), 8080, "defaults");
    }

    #[test]
    fn collections_merge_by_name() {
        let l = load_texts(&[
            (
                "10-remotes.yaml",
                "remotes:\n  epel9:\n    type: rpm\n    url: https://a.example/epel/9/\n  vendor:\n    type: rpm\n    url: https://v.example/\n",
            ),
            (
                "20-repos.yaml",
                "repositories:\n  - name: epel9\n    remotes: [epel9]\n    publications:\n      - path: epel/9\n        follow: latest\n",
            ),
            ("30-site.yaml", "remotes:\n  epel9:\n    url: https://mirror.example/epel/9/\n"),
            ("40-keys.yaml", "signing_keys:\n  repo:\n    secret_key_file: /etc/rustyrepo/keys/repo.asc\n"),
        ])
        .unwrap();
        assert_eq!(l.declared.remotes.len(), 2);
        let epel = l.declared.remotes.iter().find(|r| r.name == "epel9").unwrap();
        assert_eq!(epel.url, "https://mirror.example/epel/9/", "one field overridden by a later file");
        assert_eq!(l.declared.repositories[0].name, "epel9");
        assert_eq!(l.declared.signing_keys[0].name, "repo");

        // Round trip through the YAML rendering.
        let text = to_yaml(Some(&l.config), &l.declared).unwrap();
        let again = load_texts(&[("all.yaml", &text)]).unwrap();
        assert_eq!(again.declared, l.declared);
        assert!(text.contains("remotes:\n  epel9:"), "{text}");
    }

    #[test]
    fn errors_name_the_file_and_the_key() {
        let e = load_texts(&[("10-a.yaml", "log:\n  level: info\n"), ("20-b.yaml", "log:\n  formatt: json\n")])
            .unwrap_err()
            .to_string();
        assert!(e.contains("20-b.yaml") && e.contains("log") && e.contains("formatt"), "{e}");

        let e = load_texts(&[
            ("10-a.yaml", "remotes:\n  x:\n    type: rpm\n    url: https://x.example/\n"),
            ("20-b.yaml", "remotes:\n  x:\n    type: zip\n"),
        ])
        .unwrap_err()
        .to_string();
        assert!(e.contains("20-b.yaml") && e.contains("remotes.x"), "{e}");

        let e = load_texts(&[("a.yaml", "- 1\n")]).unwrap_err().to_string();
        assert!(e.contains("mapping"), "{e}");
        let e = load_texts(&[("a.yaml", "remotes:\n  a:\n    name: b\n    type: rpm\n    url: https://x/\n")])
            .unwrap_err()
            .to_string();
        assert!(e.contains("differs"), "{e}");
    }

    #[test]
    fn toml_file_still_loads() {
        let l = load_texts(&[(
            "rustyrepo.toml",
            "data_dir = \"/srv/rr\"\n[log]\nformat = \"text\"\n[[remote]]\nname = \"x\"\ntype = \"rpm\"\nurl = \"https://x.example/\"\n",
        )])
        .unwrap();
        assert_eq!(l.config.data_dir, PathBuf::from("/srv/rr"));
        assert_eq!(l.declared.remotes[0].name, "x");
    }
}
