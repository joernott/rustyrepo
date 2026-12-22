//! Configuration model for remotes and repositories (as declared in the
//! configuration files and for `apply`, also stored as JSON specs in the
//! database).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::secrets::{MasterKey, SecretError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Rpm,
    Deb,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rpm => "rpm",
            Self::Deb => "deb",
        }
    }
}

impl std::str::FromStr for Format {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "rpm" => Ok(Self::Rpm),
            "deb" => Ok(Self::Deb),
            _ => Err(format!("unknown format {s:?}")),
        }
    }
}

/// A secret given inline (files are given with `password_file`/`token_file`).
/// It is sealed with the master key before it is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Secret {
    Inline(String),
}

impl Secret {
    /// Seals an inline plaintext value (idempotent).
    pub fn seal(&self, key: &MasterKey) -> Result<Self, SecretError> {
        let Self::Inline(v) = self;
        if MasterKey::is_sealed(v) { Ok(self.clone()) } else { Ok(Self::Inline(key.seal(v.as_bytes())?)) }
    }

    /// Plaintext value (opens sealed values).
    pub fn reveal(&self, key: Option<&MasterKey>) -> Result<String, SecretError> {
        let Self::Inline(v) = self;
        if MasterKey::is_sealed(v) { key.ok_or(SecretError::Malformed)?.open_string(v) } else { Ok(v.clone()) }
    }

    pub fn redacted() -> Self {
        Self::Inline("<redacted>".into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum Auth {
    /// Username/password (HTTP basic auth or rsync daemon auth).
    Basic {
        username: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password: Option<Secret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        password_file: Option<PathBuf>,
    },
    /// HTTP bearer token.
    Bearer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<Secret>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_file: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsClient {
    /// Client certificate (PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<PathBuf>,
    /// Client key (PEM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<PathBuf>,
    /// Additional CA certificate(s) (PEM) to trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_cert: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnInaccessible {
    /// Any package we may not download fails the sync.
    #[default]
    Fail,
    /// Skip it and prune it from the metadata (strategy `prune`).
    Skip,
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteSpec {
    pub name: String,
    #[serde(rename = "type")]
    pub format: Format,
    /// Base URL: `https://`, `http://`, `file://`, `rsync://` or `ssh://user@host/path`.
    pub url: String,
    /// Further base URLs with the same content, tried on failure.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    /// URL of a mirrorlist (one base URL per line).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrorlist: Option<String>,
    /// URL of a metalink document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metalink: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Auth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls: Option<TlsClient>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    /// Trusted keys for the repository metadata signature. If set, a valid
    /// signature is required.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpg_keys: Vec<PathBuf>,
    /// Parallel downloads (default from the bootstrap configuration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<usize>,
    /// Bandwidth limit like `20M` or `500K` (bytes per second).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_limit: Option<String>,
    /// Per-request timeout, e.g. `5m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// Retries for transient errors (default 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
    /// SSH private key for `ssh://` rsync remotes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_key: Option<PathBuf>,
    /// known_hosts file for `ssh://` remotes (default: accept new host keys
    /// and pin them in the staging directory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_known_hosts: Option<PathBuf>,
    /// Also mirror installer images listed in `.treeinfo`.
    #[serde(default, skip_serializing_if = "is_default")]
    pub treeinfo: bool,

    // Partial-access upstreams (concept §4.5)
    #[serde(default, skip_serializing_if = "is_default")]
    pub on_inaccessible: OnInaccessible,
    /// How long skipped packages are not requested again (default `7d`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recheck_inaccessible: Option<String>,
    /// Maximum inaccessible packages: a number (`25`) or percentage (`60%`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inaccessible: Option<String>,

    // APT
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suites: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    /// Mirror source packages (`Sources`, `.dsc`, tarballs).
    #[serde(default, skip_serializing_if = "is_default")]
    pub sources: bool,
}

impl RemoteSpec {
    /// Seals inline secrets with the master key.
    pub fn seal_secrets(&mut self, key: &MasterKey) -> Result<(), SecretError> {
        match &mut self.auth {
            Some(Auth::Basic { password: Some(p), .. }) => *p = p.seal(key)?,
            Some(Auth::Bearer { token: Some(t), .. }) => *t = t.seal(key)?,
            _ => {}
        }
        Ok(())
    }

    /// Copy without secret values (for display and export).
    pub fn redacted(&self) -> Self {
        let mut c = self.clone();
        match &mut c.auth {
            Some(Auth::Basic { password: Some(p), .. }) => *p = Secret::redacted(),
            Some(Auth::Bearer { token: Some(t), .. }) => *t = Secret::redacted(),
            _ => {}
        }
        c
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        let schemes = ["http://", "https://", "file://", "rsync://", "ssh://"];
        if !schemes.iter().any(|s| self.url.starts_with(s)) {
            return Err(format!("remote {}: unsupported URL {:?}", self.name, self.url));
        }
        for m in &self.mirrors {
            if !schemes.iter().any(|s| m.starts_with(s)) {
                return Err(format!("remote {}: unsupported mirror URL {m:?}", self.name));
            }
        }
        if let Some(Auth::Basic { password, password_file, .. }) = &self.auth
            && password.is_some() == password_file.is_some()
        {
            return Err(format!("remote {}: give exactly one of password and password_file", self.name));
        }
        if let Some(Auth::Bearer { token, token_file }) = &self.auth
            && token.is_some() == token_file.is_some()
        {
            return Err(format!("remote {}: give exactly one of token and token_file", self.name));
        }
        if let Some(m) = &self.max_inaccessible {
            Threshold::parse(m).ok_or_else(|| format!("remote {}: invalid max_inaccessible {m:?}", self.name))?;
        }
        if let Some(b) = &self.bandwidth_limit {
            parse_bytes(b).ok_or_else(|| format!("remote {}: invalid bandwidth_limit {b:?}", self.name))?;
        }
        for (field, v) in [("timeout", &self.timeout), ("recheck_inaccessible", &self.recheck_inaccessible)] {
            if let Some(v) = v
                && crate::time::parse_duration(v).is_none()
            {
                return Err(format!("remote {}: invalid {field} {v:?}", self.name));
            }
        }
        if self.format == Format::Deb && self.suites.is_empty() {
            return Err(format!("remote {}: APT remotes need at least one suite", self.name));
        }
        Ok(())
    }
}

/// An absolute or relative limit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Threshold {
    Count(u64),
    Percent(f64),
}

impl Threshold {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let Some(p) = s.strip_suffix('%') {
            let v: f64 = p.trim().parse().ok()?;
            (0.0..=100.0).contains(&v).then_some(Self::Percent(v))
        } else {
            s.parse().ok().map(Self::Count)
        }
    }

    /// Whether `n` of `total` exceeds the threshold.
    pub fn exceeded(self, n: u64, total: u64) -> bool {
        match self {
            Self::Count(c) => n > c,
            Self::Percent(p) => total > 0 && (n as f64) * 100.0 / (total as f64) > p,
        }
    }
}

/// Parses `500K`, `20M`, `1G` (bytes, binary multiples) or a plain number.
pub fn parse_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last()? {
        'K' | 'k' => (&s[..s.len() - 1], 1024),
        'M' | 'm' => (&s[..s.len() - 1], 1024 * 1024),
        'G' | 'g' => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    num.trim().parse::<u64>().ok().map(|n| n * mult)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    #[default]
    Mirror,
    Prune,
    Rebuild,
    /// No upstream: the repository consists of uploaded packages only.
    Hosted,
}

impl Strategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mirror => "mirror",
            Self::Prune => "prune",
            Self::Rebuild => "rebuild",
            Self::Hosted => "hosted",
        }
    }

    /// Value of the `strategy` column: hosted repositories are built the
    /// way `rebuild` builds them, and the column predates the name.
    pub fn stored_as(self) -> &'static str {
        match self {
            Self::Hosted => "rebuild",
            other => other.as_str(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    /// Number of snapshots to keep (published snapshots are always kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filters {
    /// Keep only these architectures (`noarch`/`all` are always kept).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    /// Package name globs to include (default: all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Package name globs to exclude.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Keep only the newest N versions of each name/arch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_newest: Option<u32>,
    /// Drop packages built before this date (`YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_than: Option<String>,
    /// Drop packages built after this date (`YYYY-MM-DD`), e.g. to freeze a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older_than: Option<String>,
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationSpec {
    /// URL path below the content root, e.g. `rocky/9/BaseOS/x86_64/os`.
    pub path: String,
    /// `latest`: follow the newest snapshot. Omitted: pinned, moved by promotion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
    /// Restricts access on the content listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<Access>,
}

/// Access rules of a publication. If both are set, a client must pass both.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    /// Client addresses or networks (`10.0.0.0/8`, `2001:db8::/32`, `192.0.2.7`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Content users (`rustyrepo content-user set`) allowed via HTTP basic auth.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub users: Vec<String>,
}

/// An IP network in CIDR notation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: std::net::IpAddr,
    prefix: u8,
}

impl Cidr {
    pub fn parse(s: &str) -> Result<Self, String> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: std::net::IpAddr = a.trim().parse().map_err(|_| format!("invalid address {s:?}"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            Some(p) => {
                p.trim().parse::<u8>().ok().filter(|p| *p <= max).ok_or_else(|| format!("invalid prefix in {s:?}"))?
            }
            None => max,
        };
        Ok(Self { addr, prefix })
    }

    pub fn contains(&self, ip: std::net::IpAddr) -> bool {
        let ip = match ip {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map(std::net::IpAddr::V4).unwrap_or(ip),
            v4 => v4,
        };
        let (a, b, bits) = match (self.addr, ip) {
            (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) => (u32::from(a) as u128, u32::from(b) as u128, 32),
            (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) => (u128::from(a), u128::from(b), 128),
            _ => return false,
        };
        if self.prefix == 0 {
            return true;
        }
        let shift = bits - u32::from(self.prefix);
        (a >> shift) == (b >> shift)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Follow {
    Latest,
}

/// Settings for APT repositories we generate (`rebuild` with uploads).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AptOptions {
    /// Suite (and codename) of the generated repository, default `stable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite: Option<String>,
    /// Component uploads go into, default `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    /// Architectures to publish (`all` packages appear in each), default `amd64`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub architectures: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl AptOptions {
    pub fn suite(&self) -> &str {
        self.suite.as_deref().unwrap_or("stable")
    }
    pub fn component(&self) -> &str {
        self.component.as_deref().unwrap_or("main")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositorySpec {
    pub name: String,
    /// Required only when the repository has no remotes.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
    /// Operating system the packages are for (`debian`, `almalinux`, ...).
    /// Only shown in the web UI, which guesses it when this is not set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remotes: Vec<String>,
    /// `upload` to allow uploaded packages (strategy `rebuild`; strategy
    /// `hosted` always takes uploads).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    #[serde(default)]
    pub strategy: Strategy,
    /// Strategy `mirror`: replace the upstream signature with ours.
    #[serde(default, skip_serializing_if = "is_default")]
    pub resign: bool,
    /// APT: suite, component and architectures of generated repositories.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apt: Option<AptOptions>,
    /// Uploaded packages must be signed by one of these keys (optional).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upload_gpg_keys: Vec<std::path::PathBuf>,
    /// Signing key name (strategies `prune`/`rebuild`, or `resign`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    /// Cron expression for the scheduler (daemon mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub retention: Retention,
    #[serde(default, skip_serializing_if = "Filters::is_empty")]
    pub filters: Filters,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publications: Vec<PublicationSpec>,
}

impl RepositorySpec {
    /// Whether packages can be uploaded into this repository.
    pub fn accepts_uploads(&self) -> bool {
        match self.strategy {
            Strategy::Hosted => true,
            Strategy::Rebuild => self.sources.iter().any(|s| s == "upload"),
            Strategy::Mirror | Strategy::Prune => false,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        let n = &self.name;
        if let Some(os) = &self.os
            && (os.is_empty()
                || os.len() > 40
                || !os.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
        {
            return Err(format!("repository {n}: invalid os {os:?} (lower-case letters, digits and '-')"));
        }
        if self.strategy == Strategy::Hosted && !self.remotes.is_empty() {
            return Err(format!(
                "repository {n}: strategy hosted takes uploads only; use mirror, prune or rebuild with a remote"
            ));
        }
        if self.remotes.is_empty() && self.sources.is_empty() && self.strategy != Strategy::Hosted {
            return Err(format!("repository {n}: needs at least one remote or source"));
        }
        if self.remotes.is_empty() && self.format.is_none() {
            return Err(format!("repository {n}: `type` is required without remotes"));
        }
        for s in &self.sources {
            if s != "upload" {
                return Err(format!("repository {n}: unknown source {s:?}"));
            }
        }
        if self.remotes.is_empty() && matches!(self.strategy, Strategy::Mirror | Strategy::Prune) {
            return Err(format!(
                "repository {n}: strategy {} needs a remote; a repository of uploaded packages only uses strategy hosted",
                self.strategy.as_str()
            ));
        }
        match self.strategy {
            Strategy::Mirror => {
                if self.remotes.len() != 1 || !self.sources.is_empty() {
                    return Err(format!("repository {n}: strategy mirror needs exactly one remote and no uploads"));
                }
                if !self.filters.is_empty() {
                    return Err(format!("repository {n}: filters need strategy prune or rebuild"));
                }
                if self.resign && self.signing_key.is_none() {
                    return Err(format!("repository {n}: resign needs signing_key"));
                }
            }
            Strategy::Prune => {
                if self.remotes.len() != 1 || !self.sources.is_empty() {
                    return Err(format!("repository {n}: strategy prune needs exactly one remote and no uploads"));
                }
                if self.signing_key.is_none() {
                    return Err(format!("repository {n}: strategy prune needs signing_key"));
                }
            }
            Strategy::Rebuild | Strategy::Hosted => {}
        }
        if self.resign && self.strategy != Strategy::Mirror {
            return Err(format!("repository {n}: resign only applies to strategy mirror"));
        }
        for p in &self.publications {
            if let Some(a) = &p.access {
                for c in &a.allow {
                    Cidr::parse(c).map_err(|e| format!("repository {n}, publication {}: {e}", p.path))?;
                }
            }
            validate_publication_path(&p.path).map_err(|e| format!("repository {n}: {e}"))?;
        }
        if let Some(a) = &self.apt {
            for v in [a.suite(), a.component()].into_iter().chain(a.architectures.iter().map(String::as_str)) {
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
                    return Err(format!("repository {n}: invalid APT name {v:?}"));
                }
            }
        }
        for d in [&self.filters.newer_than, &self.filters.older_than].into_iter().flatten() {
            parse_date(d).ok_or_else(|| format!("repository {n}: invalid date {d:?} (use YYYY-MM-DD)"))?;
        }
        Ok(())
    }
}

/// Parses `YYYY-MM-DD` to Unix seconds (UTC midnight).
pub fn parse_date(s: &str) -> Option<i64> {
    let d: jiff::civil::Date = s.parse().ok()?;
    jiff::tz::TimeZone::UTC.to_timestamp(d.to_datetime(jiff::civil::Time::midnight())).ok().map(|t| t.as_second())
}

pub fn validate_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.starts_with('.');
    if ok { Ok(()) } else { Err(format!("invalid name {name:?} (use letters, digits, '-', '_', '.')")) }
}

pub fn validate_publication_path(path: &str) -> Result<(), String> {
    let rel = crate::RelPath::new(path).map_err(|e| e.to_string())?;
    if rel.as_str() != path.trim_matches('/') {
        return Err(format!("publication path {path:?} is not normalised"));
    }
    if rel.as_str().split('/').any(|c| c.starts_with('.')) {
        return Err(format!("publication path {path:?}: components must not start with '.'"));
    }
    Ok(())
}

/// Two publication paths conflict when one contains the other.
pub fn publication_paths_overlap(a: &str, b: &str) -> bool {
    let a = a.trim_matches('/');
    let b = b.trim_matches('/');
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

/// A signing key declared in the configuration: an existing secret key in
/// a file, or an external signing command with its public key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SigningKeySpec {
    pub name: String,
    /// OpenPGP secret key (armored or binary).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key_file: Option<PathBuf>,
    /// File with the passphrase of `secret_key_file`, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase_file: Option<PathBuf>,
    /// For an external signer: the public key ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_file: Option<PathBuf>,
    /// ... and the command (see `rustyrepo key add-external`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

impl SigningKeySpec {
    pub fn validate(&self) -> Result<(), String> {
        validate_name(&self.name)?;
        let n = &self.name;
        match (&self.secret_key_file, &self.public_key_file, &self.command) {
            (Some(_), None, None) => Ok(()),
            (None, Some(_), Some(_)) if self.passphrase_file.is_none() => Ok(()),
            _ => Err(format!(
                "signing key {n}: give secret_key_file (with an optional passphrase_file), \
                 or public_key_file and command"
            )),
        }
    }
}

/// Declared remotes, repositories and signing keys: the document of
/// `rustyrepo apply -f` and the declarative part of the configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyFile {
    #[serde(default, rename = "remote", alias = "remotes", skip_serializing_if = "Vec::is_empty")]
    pub remotes: Vec<RemoteSpec>,
    #[serde(default, rename = "repository", alias = "repositories", skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<RepositorySpec>,
    #[serde(default, rename = "signing_key", alias = "signing_keys", skip_serializing_if = "Vec::is_empty")]
    pub signing_keys: Vec<SigningKeySpec>,
    #[serde(default, rename = "monitor", alias = "monitors", skip_serializing_if = "Vec::is_empty")]
    pub monitors: Vec<crate::monitor::MonitorSpec>,
}

impl ApplyFile {
    /// Parses a TOML document (`[[remote]]`, `[[repository]]`).
    pub fn parse(text: &str) -> Result<Self, String> {
        let f: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        f.validate()?;
        Ok(f)
    }

    pub fn is_empty(&self) -> bool {
        self.remotes.is_empty()
            && self.repositories.is_empty()
            && self.signing_keys.is_empty()
            && self.monitors.is_empty()
    }

    /// Validation across documents: references, duplicates, publication overlaps.
    pub fn validate(&self) -> Result<(), String> {
        let mut keys = std::collections::HashSet::new();
        for k in &self.signing_keys {
            k.validate()?;
            if !keys.insert(&k.name) {
                return Err(format!("duplicate signing key {}", k.name));
            }
        }
        let mut names = std::collections::HashSet::new();
        for r in &self.remotes {
            r.validate()?;
            if !names.insert(&r.name) {
                return Err(format!("duplicate remote {}", r.name));
            }
        }
        let mut repos = std::collections::HashSet::new();
        let mut pubs: Vec<(&str, &str)> = Vec::new();
        for r in &self.repositories {
            r.validate()?;
            if !repos.insert(&r.name) {
                return Err(format!("duplicate repository {}", r.name));
            }
            for p in &r.publications {
                for (other, owner) in &pubs {
                    if publication_paths_overlap(&p.path, other) {
                        return Err(format!("publication {} of {} overlaps with {other} of {owner}", p.path, r.name));
                    }
                }
                pubs.push((&p.path, &r.name));
            }
        }
        let mut monitors = std::collections::HashSet::new();
        for m in &self.monitors {
            m.validate()?;
            if !monitors.insert(&m.name) {
                return Err(format!("duplicate monitor {}", m.name));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_strategy() {
        let parse = |text: &str| -> Result<(), String> {
            let r: RepositorySpec = toml::from_str(text).map_err(|e| e.to_string())?;
            r.validate()
        };
        // Uploads only: no remote, no `sources` needed.
        let spec: RepositorySpec =
            toml::from_str("name = \"own\"\ntype = \"deb\"\nstrategy = \"hosted\"\nos = \"debian\"").unwrap();
        spec.validate().unwrap();
        assert!(spec.accepts_uploads());
        assert_eq!(spec.strategy.stored_as(), "rebuild");
        // The older spelling keeps working.
        parse("name = \"own\"\ntype = \"rpm\"\nstrategy = \"rebuild\"\nsources = [\"upload\"]").unwrap();
        let e = parse("name = \"own\"\nremotes = [\"up\"]\nstrategy = \"hosted\"").unwrap_err();
        assert!(e.contains("uploads only"), "{e}");
        let e = parse("name = \"own\"\ntype = \"rpm\"\nstrategy = \"hosted\"\nos = \"Debian 13\"").unwrap_err();
        assert!(e.contains("invalid os"), "{e}");
        // The message for the other strategies says what to use instead.
        for s in ["mirror", "prune"] {
            let e = parse(&format!("name = \"own\"\ntype = \"rpm\"\nsources = [\"upload\"]\nstrategy = \"{s}\""))
                .unwrap_err();
            assert!(e.contains("strategy hosted"), "{e}");
        }
    }

    #[test]
    fn cidr() {
        let c = Cidr::parse("10.1.0.0/16").unwrap();
        assert!(c.contains("10.1.2.3".parse().unwrap()));
        assert!(!c.contains("10.2.0.1".parse().unwrap()));
        assert!(c.contains("::ffff:10.1.9.9".parse().unwrap()), "IPv4-mapped IPv6");
        assert!(Cidr::parse("192.0.2.7").unwrap().contains("192.0.2.7".parse().unwrap()));
        assert!(!Cidr::parse("192.0.2.7").unwrap().contains("192.0.2.8".parse().unwrap()));
        assert!(Cidr::parse("2001:db8::/32").unwrap().contains("2001:db8:1::5".parse().unwrap()));
        assert!(!Cidr::parse("2001:db8::/32").unwrap().contains("10.0.0.1".parse().unwrap()));
        assert!(Cidr::parse("0.0.0.0/0").unwrap().contains("8.8.8.8".parse().unwrap()));
        for bad in ["10.0.0.0/33", "x", "10.0.0/8", "::/129"] {
            assert!(Cidr::parse(bad).is_err(), "{bad}");
        }
    }

    const EXAMPLE: &str = r#"
[[remote]]
name = "vendor-x"
type = "rpm"
url = "https://repo.vendor-x.example/el9/"
auth = { type = "basic", username = "acme", password = "s3cret" }
gpg_keys = ["/etc/rustyrepo/keys/vendor-x.asc"]
on_inaccessible = "skip"
recheck_inaccessible = "7d"
max_inaccessible = "60%"

[[remote]]
name = "rocky9-baseos"
type = "rpm"
url = "rsync://mirror.example/rocky/9/BaseOS/x86_64/os/"

[[repository]]
name = "vendor-x-el9"
remotes = ["vendor-x"]
strategy = "prune"
signing_key = "rr"
publications = [{ path = "vendor-x/el9", follow = "latest" }]

[[repository]]
name = "rocky9-baseos"
remotes = ["rocky9-baseos"]
schedule = "0 3 * * *"
retention = { snapshots = 14 }
publications = [
  { path = "rocky/9/BaseOS/x86_64/os", follow = "latest" },
  { path = "rocky/9/BaseOS/x86_64/prod" },
]
"#;

    #[test]
    fn parses_example() {
        let f = ApplyFile::parse(EXAMPLE).unwrap();
        assert_eq!(f.remotes.len(), 2);
        assert_eq!(f.repositories[1].strategy, Strategy::Mirror);
        assert_eq!(f.remotes[0].on_inaccessible, OnInaccessible::Skip);
        // Round trip through TOML.
        let again = ApplyFile::parse(&toml::to_string(&f).unwrap()).unwrap();
        assert_eq!(again, f);
    }

    #[test]
    fn secrets_are_sealed_and_redacted() {
        let f = ApplyFile::parse(EXAMPLE).unwrap();
        let key = MasterKey::generate().unwrap();
        let mut r = f.remotes[0].clone();
        r.seal_secrets(&key).unwrap();
        let Some(Auth::Basic { password: Some(p), .. }) = &r.auth else { panic!() };
        assert!(matches!(p, Secret::Inline(v) if v.starts_with("rrs1:")));
        assert_eq!(p.reveal(Some(&key)).unwrap(), "s3cret");
        let red = toml::to_string(&r.redacted()).unwrap();
        assert!(!red.contains("rrs1:") && red.contains("<redacted>"));
    }

    #[test]
    fn rejects_invalid() {
        let bad = EXAMPLE.replace("path = \"rocky/9/BaseOS/x86_64/prod\"", "path = \"rocky/9\"");
        assert!(ApplyFile::parse(&bad).unwrap_err().contains("overlaps"));
        let bad = EXAMPLE.replace("strategy = \"prune\"\nsigning_key = \"rr\"", "strategy = \"prune\"");
        assert!(ApplyFile::parse(&bad).is_err());
        let bad = EXAMPLE.replace("max_inaccessible = \"60%\"", "max_inaccessible = \"lots\"");
        assert!(ApplyFile::parse(&bad).is_err());
        let bad = EXAMPLE.replace("path = \"vendor-x/el9\"", "path = \"../x\"");
        assert!(ApplyFile::parse(&bad).is_err());
        let bad = EXAMPLE.replace("url = \"rsync://", "url = \"ftp://");
        assert!(ApplyFile::parse(&bad).is_err());
    }

    #[test]
    fn thresholds_and_bytes() {
        assert!(Threshold::parse("60%").unwrap().exceeded(61, 100));
        assert!(!Threshold::parse("60%").unwrap().exceeded(60, 100));
        assert!(Threshold::parse("5").unwrap().exceeded(6, 1000));
        assert!(Threshold::parse("101%").is_none());
        assert_eq!(parse_bytes("20M"), Some(20 * 1024 * 1024));
        assert_eq!(parse_bytes("100"), Some(100));
        assert_eq!(parse_date("2026-01-01"), Some(1_767_225_600));
    }
}
