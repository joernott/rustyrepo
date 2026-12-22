//! Loading the configuration from a directory of YAML files, or from one
//! YAML or TOML file.
//!
//! A directory is what configuration management (Puppet, Ansible) wants:
//! every `*.yaml`/`*.yml` file in it is read in the order of the file names
//! and merged into one document. Mappings merge key by key, anything else
//! (scalars, lists) is replaced by the later file.
//!
//! Besides the daemon settings ([`Config`]) the document may declare
//! `remotes`, `repositories`, `signing_keys` and `monitors`. Each is a mapping from the
//! name to the definition (or a list of definitions with a `name`), so that
//! one file per remote or repository works.
//!
//! One file of the directory belongs to the daemon: [`MANAGED_FILE`]. It
//! holds the remotes, repositories and monitors that were created or changed through
//! the web UI or the API, is read last, and its definitions replace those of
//! the other files as a whole.

use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::config::{Config, ConfigError};
use crate::model::ApplyFile;

/// Top-level keys that hold named definitions: (canonical key, alias).
const COLLECTIONS: [(&str, &str); 4] =
    [("remotes", "remote"), ("repositories", "repository"), ("signing_keys", "signing_key"), ("monitors", "monitor")];

/// The file of a configuration directory that the daemon writes: changes
/// made through the web UI or the API.
pub const MANAGED_FILE: &str = "zz-rustyrepo-managed.yaml";

const MANAGED_HEADER: &str = "\
# Written by rustyrepo: remotes, repositories and monitors created or changed
# through the web UI or the API. A definition here replaces the definition of
# the same name in the other files of this directory as a whole.
# To hand an object back to those files, delete its entry here and run
# `rustyrepo reload`. Passwords are not stored here (the database has them).
";

/// The configuration as loaded from disk.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub config: Config,
    /// Declared remotes, repositories and signing keys.
    pub declared: ApplyFile,
    /// The files that were read, in merge order.
    pub files: Vec<PathBuf>,
    /// Where changes made through the API go (configuration directories only).
    pub managed: Option<ManagedFile>,
    /// Definitions of other files that [`MANAGED_FILE`] replaces:
    /// (collection, name, file).
    pub overridden: Vec<(String, String, PathBuf)>,
}

fn is_managed(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(MANAGED_FILE)
}

/// [`MANAGED_FILE`] of a configuration directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedFile {
    pub path: PathBuf,
}

static MANAGED_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl ManagedFile {
    /// The managed file of `config`, if that is a directory.
    pub fn of(config: &Path) -> Option<Self> {
        config.is_dir().then(|| Self { path: config.join(MANAGED_FILE) })
    }

    fn read(&self) -> Result<Map<String, Value>, ConfigError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => match parse_text(&self.path, &text)? {
                Value::Object(m) => Ok(m),
                _ => Ok(Map::new()),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
            Err(source) => Err(ConfigError::Read { path: self.path.clone(), source }),
        }
    }

    /// Stores the definitions of `set` and drops those named in `remove`
    /// (collection, name); everything else in the file stays.
    pub fn update(&self, set: &ApplyFile, remove: &[(&str, &str)]) -> Result<(), ConfigError> {
        let _guard = MANAGED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut top = self.read()?;
        let fail = |msg: String| invalid(&self.path, msg);
        let Value::Object(decl) = serde_json::to_value(set).map_err(|e| fail(e.to_string()))? else {
            return Err(fail("declarations do not serialise to a mapping".into()));
        };
        for (key, alias) in COLLECTIONS {
            let Some(Value::Array(items)) = decl.get(alias) else { continue };
            for item in items {
                let Value::Object(mut def) = item.clone() else { continue };
                let Some(Value::String(name)) = def.remove("name") else { continue };
                let slot = top.entry(key).or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(m) = slot {
                    m.insert(name, Value::Object(def));
                }
            }
        }
        for (key, name) in remove {
            if let Some(Value::Object(m)) = top.get_mut(*key) {
                m.remove(*name);
            }
        }
        // Reading names each entry (see `named`); the key is its name already.
        for (key, _) in COLLECTIONS {
            if let Some(Value::Object(m)) = top.get_mut(key) {
                for def in m.values_mut() {
                    if let Value::Object(d) = def {
                        d.remove("name");
                    }
                }
            }
        }
        top.retain(|_, v| !matches!(v, Value::Object(m) if m.is_empty()));
        let body = if top.is_empty() {
            String::new()
        } else {
            serde_saphyr::to_string(&Value::Object(top)).map_err(|e| fail(e.to_string()))?
        };
        self.write(&format!("{MANAGED_HEADER}{body}"))
    }

    /// Atomically where the directory allows it; otherwise (only the file
    /// itself is writable, as under the packaged systemd unit) in place.
    fn write(&self, text: &str) -> Result<(), ConfigError> {
        use std::io::Write;
        let tmp = self.path.with_extension("yaml.tmp");
        let atomic = (|| -> std::io::Result<()> {
            let mut f = open_private(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        })();
        if atomic.is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp);
        (|| -> std::io::Result<()> {
            let mut f = open_private(&self.path)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()
        })()
        .map_err(|source| ConfigError::Read { path: self.path.clone(), source })
    }

    /// The other file of the directory that defines `name` in `collection`
    /// (`remotes`, `repositories`), if any.
    pub fn declared_elsewhere(&self, collection: &str, name: &str) -> Result<Option<PathBuf>, ConfigError> {
        let Some(dir) = self.path.parent() else { return Ok(None) };
        for f in config_files(dir)?.into_iter().rev() {
            if is_managed(&f) {
                continue;
            }
            if read_file(&f)?.get(collection).and_then(|c| c.get(name)).is_some() {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }
}

fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o640).open(path)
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
    // The daemon's own file is read last, whatever the other names are.
    files.sort_by(|a, b| (is_managed(a), a.file_name()).cmp(&(is_managed(b), b.file_name())));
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
    let mut loaded = build(sources)?;
    loaded.managed = ManagedFile::of(path);
    Ok(loaded)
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
    let mut overridden = Vec::new();
    for (path, v) in &sources.files {
        if is_managed(path) {
            // Whole definitions, and nothing but definitions: the daemon can
            // write this file, and must not be able to change its settings.
            let Value::Object(top) = v else { continue };
            for (key, items) in top {
                if !COLLECTIONS.iter().any(|(k, _)| k == key) {
                    return Err(invalid(
                        path,
                        format!("{key}: this file may only hold remotes, repositories and monitors"),
                    ));
                }
                let (Value::Object(items), Some(Value::Object(before))) = (items, merged.get_mut(key)) else {
                    continue;
                };
                for name in items.keys() {
                    if before.remove(name).is_some() {
                        let at = [key.clone(), name.clone()];
                        let file = sources.files.iter().rev().find(|(p, v)| !is_managed(p) && defines(v, &at));
                        overridden.push((
                            key.clone(),
                            name.clone(),
                            file.map_or_else(|| path.clone(), |(p, _)| p.clone()),
                        ));
                    }
                }
            }
        }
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
                "monitors" => declared.monitors.push(sources.typed(&at, def)?),
                _ => declared.signing_keys.push(sources.typed(&at, def)?),
            }
        }
    }
    let config: Config = sources.typed(&[], Value::Object(top))?;
    config.validate().map_err(|msg| ConfigError::Invalid { path: sources.root.clone(), msg })?;
    declared.validate().map_err(|msg| ConfigError::Invalid { path: sources.root.clone(), msg })?;
    Ok(Loaded {
        config,
        declared,
        files: sources.files.into_iter().map(|(p, _)| p).collect(),
        managed: None,
        overridden,
    })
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
    fn managed_file_replaces_whole_definitions() {
        let d = tempfile::tempdir().unwrap();
        let w = |n: &str, t: &str| std::fs::write(d.path().join(n), t).unwrap();
        w(
            "10-site.yaml",
            "remotes:\n  up:\n    type: rpm\n    url: https://a.example/\n    proxy: http://proxy.example:3128\n\
             repositories:\n  el9:\n    remotes: [up]\n    schedule: '0 3 * * *'\n  other:\n    remotes: [up]\n",
        );
        // Sorts after the managed file by name, is still read before it.
        w("zzz-late.yaml", "log:\n  level: warn\n");
        let l = load(d.path()).unwrap();
        let managed = l.managed.clone().unwrap();
        assert!(l.overridden.is_empty());
        assert_eq!(managed.declared_elsewhere("repositories", "el9").unwrap(), Some(d.path().join("10-site.yaml")));
        assert_eq!(managed.declared_elsewhere("repositories", "new").unwrap(), None);

        // The UI dropped the schedule of el9 and created a repository.
        let mut set = ApplyFile::default();
        let mut el9 = l.declared.repositories.iter().find(|r| r.name == "el9").unwrap().clone();
        el9.schedule = None;
        let mut new = el9.clone();
        new.name = "new".into();
        set.repositories = vec![el9, new];
        managed.update(&set, &[]).unwrap();
        let text = std::fs::read_to_string(&managed.path).unwrap();
        assert!(text.starts_with("# Written by rustyrepo"), "{text}");

        let l = load(d.path()).unwrap();
        assert_eq!(l.files.last().unwrap(), &managed.path);
        let get = |l: &Loaded, n: &str| l.declared.repositories.iter().find(|r| r.name == n).cloned();
        assert_eq!(get(&l, "el9").unwrap().schedule, None, "not merged with the older definition");
        assert!(get(&l, "new").is_some() && get(&l, "other").is_some());
        assert_eq!(l.declared.remotes[0].proxy.as_deref(), Some("http://proxy.example:3128"));
        assert_eq!(l.overridden, [("repositories".to_string(), "el9".to_string(), d.path().join("10-site.yaml"))]);
        assert_eq!(l.config.log.level, "warn");

        // A later change leaves the other entries as they were written.
        managed.update(&ApplyFile::default(), &[("repositories", "nothing")]).unwrap();
        let again = std::fs::read_to_string(&managed.path).unwrap();
        assert_eq!(again, text);
        assert!(!again.contains("name:"), "{again}");

        // Removing the entries hands el9 back to the other file.
        managed.update(&ApplyFile::default(), &[("repositories", "el9"), ("repositories", "new")]).unwrap();
        let l = load(d.path()).unwrap();
        assert_eq!(get(&l, "el9").unwrap().schedule.as_deref(), Some("0 3 * * *"));
        assert!(get(&l, "new").is_none() && l.overridden.is_empty());

        // Settings do not belong in the daemon's file.
        w(MANAGED_FILE, "auth:\n  session_idle: 1h\n");
        let e = load(d.path()).unwrap_err().to_string();
        assert!(e.contains(MANAGED_FILE) && e.contains("auth"), "{e}");
    }

    #[test]
    fn monitors_load_and_write_back() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("20-monitors.yaml"),
            "repositories:\n  tools:\n    type: rpm\n    strategy: hosted\n\
             monitors:\n  rr:\n    repository: tools\n    package: rustyrepo\n    notify: false\n\
             \x20   source:\n      type: github-release\n      url: https://github.com/o/rustyrepo\n\
             \x20   action:\n      type: download\n      assets: 'x86_64\\.rpm$'\n",
        )
        .unwrap();
        let l = load(d.path()).unwrap();
        let m = &l.declared.monitors[0];
        assert_eq!((m.name.as_str(), m.notify), ("rr", false));
        let managed = l.managed.clone().unwrap();
        assert!(managed.declared_elsewhere("monitors", "rr").unwrap().is_some());
        // Written back by the API: keyed by name, read again.
        let mut other = m.clone();
        other.name = "other".into();
        let set = ApplyFile { monitors: vec![other], ..Default::default() };
        managed.update(&set, &[]).unwrap();
        let text = std::fs::read_to_string(&managed.path).unwrap();
        assert!(text.contains("monitors:\n  other:"), "{text}");
        let l = load(d.path()).unwrap();
        assert_eq!(l.declared.monitors.len(), 2);
        managed.update(&ApplyFile::default(), &[("monitors", "other")]).unwrap();
        assert_eq!(load(d.path()).unwrap().declared.monitors.len(), 1);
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
