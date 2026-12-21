//! LDAP login for Active Directory, Samba AD and OpenLDAP.
//!
//! Flow: bind with the service account (or anonymously), search the user
//! with `user_filter`, collect groups (`memberOf`, a group search, or AD's
//! `LDAP_MATCHING_RULE_IN_CHAIN` for nested groups), then bind as the user
//! with the given password. All values put into filters are escaped
//! (RFC 4515); empty passwords are refused (they would be anonymous binds).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ldap3::{LdapConnAsync, LdapConnSettings, Scope, SearchEntry, ldap_escape};
use rr_core::auth_config::{DirectoryKind, GroupLookup, LdapConfig};
use rr_core::time::parse_duration;

use crate::{Role, map_role, valid_username};

/// `invalidCredentials`
const RC_INVALID_CREDENTIALS: u32 = 49;
/// AD `userAccountControl` flag of disabled accounts.
const UAC_ACCOUNTDISABLE: u64 = 0x2;
/// AD matching rule for transitive group membership.
const IN_CHAIN: &str = "1.2.840.113556.1.4.1941";

#[derive(Debug, thiserror::Error)]
pub enum LdapError {
    #[error("directory unavailable: {0}")]
    Unavailable(String),
    #[error("directory error: {0}")]
    Directory(String),
    #[error("LDAP configuration: {0}")]
    Config(String),
}

impl From<ldap3::LdapError> for LdapError {
    fn from(e: ldap3::LdapError) -> Self {
        match e {
            ldap3::LdapError::LdapResult { result } => {
                LdapError::Directory(format!("result code {}: {}", result.rc, result.text))
            }
            other => LdapError::Unavailable(other.to_string()),
        }
    }
}

/// A user found in the directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LdapUser {
    /// Login name as stored in the directory, lower case.
    pub username: String,
    pub dn: String,
    /// Group DNs.
    pub groups: Vec<String>,
    /// `None`: no group grants a role.
    pub role: Option<Role>,
}

pub struct Ldap {
    cfg: LdapConfig,
    bind_password: Option<String>,
    timeout: Duration,
    cache_ttl: Duration,
    tls: Option<Arc<rustls::ClientConfig>>,
    cache: Mutex<HashMap<String, (Instant, Option<LdapUser>)>>,
}

impl std::fmt::Debug for Ldap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ldap").field("urls", &self.cfg.urls).finish()
    }
}

/// DN in a canonical form for comparisons: lower case, no blanks around
/// separators.
pub fn normalize_dn(dn: &str) -> String {
    dn.split(',')
        .map(|rdn| {
            rdn.split_once('=')
                .map(|(a, v)| format!("{}={}", a.trim(), v.trim()))
                .unwrap_or_else(|| rdn.trim().to_string())
        })
        .collect::<Vec<_>>()
        .join(",")
        .to_lowercase()
}

/// The value of the first RDN (`CN=rr-admins,OU=…` → `rr-admins`).
fn first_rdn_value(dn: &str) -> &str {
    dn.split(',').next().and_then(|r| r.split_once('=')).map(|(_, v)| v.trim()).unwrap_or(dn)
}

/// A configured group (full DN, or just its name) against a group DN from
/// the directory.
pub fn group_matches(configured: &str, dn: &str) -> bool {
    if configured.contains('=') {
        normalize_dn(configured) == normalize_dn(dn)
    } else {
        configured.eq_ignore_ascii_case(first_rdn_value(dn))
    }
}

fn attr<'a>(e: &'a SearchEntry, name: &str) -> &'a [String] {
    e.attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_slice()).unwrap_or(&[])
}

impl Ldap {
    pub fn new(cfg: &LdapConfig) -> Result<Self, LdapError> {
        rr_fetch::http::init_crypto();
        let bind_password = match &cfg.bind_password_file {
            Some(p) => Some(
                std::fs::read_to_string(p)
                    .map_err(|e| LdapError::Config(format!("{}: {e}", p.display())))?
                    .trim_end_matches(['\n', '\r'])
                    .to_string(),
            ),
            None => None,
        };
        // An empty password would be an unauthenticated bind (RFC 4513).
        if bind_password.as_deref() == Some("") {
            return Err(LdapError::Config("bind_password_file is empty".into()));
        }
        let tls = match &cfg.ca_file {
            Some(ca) => {
                use rustls_pki_types::CertificateDer;
                use rustls_pki_types::pem::PemObject;
                let mut roots = rustls::RootCertStore::empty();
                for c in CertificateDer::pem_file_iter(ca)
                    .map_err(|e| LdapError::Config(format!("{}: {e}", ca.display())))?
                {
                    let c = c.map_err(|e| LdapError::Config(format!("{}: {e}", ca.display())))?;
                    roots.add(c).map_err(|e| LdapError::Config(format!("{}: {e}", ca.display())))?;
                }
                // The process-wide provider installed by init_crypto().
                let provider = rustls::crypto::CryptoProvider::get_default()
                    .ok_or_else(|| LdapError::Config("no TLS crypto provider".into()))?
                    .clone();
                let config = rustls::ClientConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .map_err(|e| LdapError::Config(e.to_string()))?
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                Some(Arc::new(config))
            }
            None => None,
        };
        Ok(Self {
            cfg: cfg.clone(),
            bind_password,
            timeout: parse_duration(&cfg.timeout).unwrap_or(Duration::from_secs(10)),
            cache_ttl: parse_duration(&cfg.cache).unwrap_or(Duration::from_secs(300)),
            tls,
            cache: Mutex::new(HashMap::new()),
        })
    }

    fn username_attribute(&self) -> &'static str {
        match self.cfg.kind {
            DirectoryKind::ActiveDirectory => "sAMAccountName",
            DirectoryKind::Openldap => "uid",
        }
    }

    /// Connects to the first reachable server and binds as the service
    /// account.
    async fn connect(&self) -> Result<ldap3::Ldap, LdapError> {
        let mut last = String::from("no LDAP URL");
        for url in &self.cfg.urls {
            let mut settings = LdapConnSettings::new().set_conn_timeout(self.timeout).set_starttls(self.cfg.starttls);
            if let Some(tls) = &self.tls {
                settings = settings.set_config(tls.clone());
            }
            match LdapConnAsync::with_settings(settings, url).await {
                Ok((conn, mut ldap)) => {
                    ldap3::drive!(conn);
                    let bind = match (&self.cfg.bind_dn, &self.bind_password) {
                        (Some(dn), Some(pw)) => ldap.with_timeout(self.timeout).simple_bind(dn, pw).await,
                        _ => ldap.with_timeout(self.timeout).simple_bind("", "").await,
                    };
                    match bind.map_err(LdapError::from).and_then(|r| r.success().map_err(LdapError::from)) {
                        Ok(_) => return Ok(ldap),
                        Err(LdapError::Directory(e)) => {
                            return Err(LdapError::Config(format!("service account bind at {url}: {e}")));
                        }
                        Err(e) => last = format!("{url}: {e}"),
                    }
                }
                Err(e) => last = format!("{url}: {e}"),
            }
        }
        Err(LdapError::Unavailable(last))
    }

    async fn find_user(&self, ldap: &mut ldap3::Ldap, username: &str) -> Result<Option<SearchEntry>, LdapError> {
        let filter = self.cfg.user_filter().replace("{username}", &ldap_escape(username));
        let attrs = [self.username_attribute(), "memberOf", "userAccountControl"];
        let (entries, _) = ldap
            .with_timeout(self.timeout)
            .search(&self.cfg.user_base, Scope::Subtree, &filter, attrs)
            .await?
            .success()?;
        let mut users: Vec<SearchEntry> =
            entries.into_iter().filter(|e| !e.is_ref()).map(SearchEntry::construct).collect();
        match users.len() {
            0 => Ok(None),
            1 => Ok(users.pop()),
            n => Err(LdapError::Directory(format!("{n} entries match user {username:?}; refine user_filter"))),
        }
    }

    async fn groups(
        &self,
        ldap: &mut ldap3::Ldap,
        user: &SearchEntry,
        username: &str,
    ) -> Result<Vec<String>, LdapError> {
        let filter = match self.cfg.group_lookup() {
            GroupLookup::MemberOf => return Ok(attr(user, "memberOf").to_vec()),
            GroupLookup::Search => self
                .cfg
                .group_filter()
                .replace("{dn}", &ldap_escape(&user.dn))
                .replace("{username}", &ldap_escape(username)),
            GroupLookup::Nested => format!("(&(objectClass=group)(member:{IN_CHAIN}:={}))", ldap_escape(&user.dn)),
        };
        let (entries, _) = ldap
            .with_timeout(self.timeout)
            .search(self.cfg.group_base(), Scope::Subtree, &filter, ["1.1"])
            .await?
            .success()?;
        Ok(entries.into_iter().filter(|e| !e.is_ref()).map(|e| SearchEntry::construct(e).dn).collect())
    }

    fn disabled(&self, user: &SearchEntry) -> bool {
        self.cfg.kind == DirectoryKind::ActiveDirectory
            && attr(user, "userAccountControl")
                .first()
                .and_then(|v| v.parse::<u64>().ok())
                .is_some_and(|uac| uac & UAC_ACCOUNTDISABLE != 0)
    }

    fn to_user(&self, entry: &SearchEntry, login: &str, groups: Vec<String>) -> LdapUser {
        let username =
            attr(entry, self.username_attribute()).first().map(String::as_str).unwrap_or(login).to_lowercase();
        let role = map_role(&self.cfg.roles, groups.iter().map(String::as_str), group_matches);
        LdapUser { username, dn: entry.dn.clone(), groups, role }
    }

    /// Checks a password. `Ok(None)`: unknown user, wrong password or
    /// disabled account (callers must not tell these apart).
    pub async fn authenticate(&self, username: &str, password: &str) -> Result<Option<LdapUser>, LdapError> {
        if password.is_empty() || !valid_username(username) {
            return Ok(None);
        }
        let mut ldap = self.connect().await?;
        let result = async {
            let Some(entry) = self.find_user(&mut ldap, username).await? else {
                return Ok(None);
            };
            if self.disabled(&entry) {
                return Ok(None);
            }
            let groups = self.groups(&mut ldap, &entry, username).await?;
            // Last step: the connection is bound as the user afterwards.
            let bind = ldap.with_timeout(self.timeout).simple_bind(&entry.dn, password).await?;
            match bind.rc {
                0 => Ok(Some(self.to_user(&entry, username, groups))),
                RC_INVALID_CREDENTIALS => Ok(None),
                rc => Err(LdapError::Directory(format!("user bind: result code {rc}: {}", bind.text))),
            }
        }
        .await;
        let _ = ldap.unbind().await;
        if let Ok(Some(u)) = &result {
            self.cache.lock().unwrap().insert(u.username.clone(), (Instant::now(), Some(u.clone())));
        }
        result
    }

    /// Looks a user up without a password (personal tokens are re-checked
    /// with this). Cached for `cache`.
    pub async fn lookup(&self, username: &str) -> Result<Option<LdapUser>, LdapError> {
        if let Some((at, u)) = self.cache.lock().unwrap().get(username)
            && at.elapsed() < self.cache_ttl
        {
            return Ok(u.clone());
        }
        if !valid_username(username) {
            return Ok(None);
        }
        let mut ldap = self.connect().await?;
        let result = async {
            let Some(entry) = self.find_user(&mut ldap, username).await? else {
                return Ok(None);
            };
            if self.disabled(&entry) {
                return Ok(None);
            }
            let groups = self.groups(&mut ldap, &entry, username).await?;
            Ok(Some(self.to_user(&entry, username, groups)))
        }
        .await;
        let _ = ldap.unbind().await;
        if let Ok(u) = &result {
            self.cache.lock().unwrap().insert(username.to_string(), (Instant::now(), u.clone()));
        }
        result
    }

    /// Whether the directory answers (service bind).
    pub async fn ready(&self) -> Result<(), LdapError> {
        let mut ldap = self.connect().await?;
        let _ = ldap.unbind().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dn_matching() {
        assert_eq!(
            normalize_dn("CN=RR Admins, OU=Groups ,DC=Example,DC=com"),
            "cn=rr admins,ou=groups,dc=example,dc=com"
        );
        assert!(group_matches("cn=rr-admins,ou=groups,dc=example,dc=com", "CN=rr-admins, OU=Groups,DC=example,DC=com"));
        assert!(!group_matches("cn=rr-admins,ou=groups,dc=example,dc=com", "CN=rr-admins,OU=Other,DC=example,DC=com"));
        assert!(group_matches("RR-Admins", "CN=rr-admins,OU=Groups,DC=example,DC=com"));
        assert!(!group_matches("admins", "CN=rr-admins,OU=Groups,DC=example,DC=com"));
    }

    #[test]
    fn filter_escaping() {
        // A login name cannot widen the filter.
        assert_eq!(ldap_escape("*)(uid=*"), "\\2a\\29\\28uid=\\2a");
        assert_eq!(ldap_escape("a\\b\0"), "a\\5cb\\00");
    }

    #[tokio::test]
    async fn refuses_empty_password_without_network() {
        let cfg: LdapConfig = toml::from_str(
            "kind = \"openldap\"\nurls = [\"ldap://192.0.2.1:1\"]\nuser_base = \"dc=x\"\nroles = { viewer = [\"g\"] }",
        )
        .unwrap();
        let l = Ldap::new(&cfg).unwrap();
        assert_eq!(l.authenticate("alice", "").await.unwrap(), None);
        assert_eq!(l.authenticate("", "pw").await.unwrap(), None);
    }

    #[test]
    fn empty_bind_password_is_refused() {
        let pw = std::env::temp_dir().join(format!("rr-empty-{}", std::process::id()));
        std::fs::write(&pw, "\n").unwrap();
        let cfg: LdapConfig = toml::from_str(&format!(
            "kind = \"openldap\"\nurls = [\"ldap://x\"]\nuser_base = \"dc=x\"\nbind_dn = \"cn=a\"\nbind_password_file = \"{}\"\nroles = {{ viewer = [\"g\"] }}",
            pw.display()
        ))
        .unwrap();
        assert!(matches!(Ldap::new(&cfg), Err(LdapError::Config(_))));
        let _ = std::fs::remove_file(pw);
    }

    #[tokio::test]
    async fn unreachable_directory_is_unavailable() {
        let cfg: LdapConfig = toml::from_str(
            "kind = \"openldap\"\nurls = [\"ldap://127.0.0.1:9\"]\nuser_base = \"dc=x\"\ntimeout = \"2s\"\nroles = { viewer = [\"g\"] }",
        )
        .unwrap();
        let l = Ldap::new(&cfg).unwrap();
        assert!(matches!(l.authenticate("alice", "pw").await, Err(LdapError::Unavailable(_))));
    }
}
