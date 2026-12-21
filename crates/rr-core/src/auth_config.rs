//! `[auth]` section of the bootstrap configuration: sessions, the
//! break-glass account `root`, LDAP and OIDC.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::model::Cidr;
use crate::time::parse_duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    /// Base URL of the admin listener as browsers see it, e.g.
    /// `https://rustyrepo.example.com`. Needed for OIDC (redirect URI).
    pub public_url: Option<String>,
    /// Absolute session lifetime: the longest a login lasts.
    pub session_lifetime: String,
    /// Sessions end after this long without a request (staying logged in).
    pub session_idle: String,
    /// Mark session cookies `Secure`. Browsers accept them on
    /// `http://localhost`; set to false only for plain HTTP on other hosts.
    pub secure_cookies: bool,
    /// Longest lifetime of a personal API token.
    pub max_token_lifetime: String,
    /// Failed password logins per user or address before lockout.
    pub max_failures: u32,
    /// Longest lockout; the lockout doubles with every further failure.
    pub lockout: String,
    /// Reverse proxies whose `X-Forwarded-For` is trusted (CIDRs).
    pub trusted_proxies: Vec<String>,
    pub root: RootConfig,
    pub ldap: Option<LdapConfig>,
    pub oidc: Option<OidcConfig>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            public_url: None,
            session_lifetime: "12h".into(),
            session_idle: "8h".into(),
            secure_cookies: true,
            max_token_lifetime: "90d".into(),
            max_failures: 5,
            lockout: "15m".into(),
            trusted_proxies: Vec::new(),
            root: RootConfig::default(),
            ldap: None,
            oidc: None,
        }
    }
}

/// The break-glass account `root`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RootConfig {
    /// Source networks root may log in from.
    pub allow: Vec<String>,
    /// Absolute lifetime of a root session; default: `auth.session_lifetime`.
    /// The idle timeout `auth.session_idle` applies as well.
    pub session_lifetime: Option<String>,
    /// URL that receives a JSON POST on every root login attempt.
    pub webhook: Option<String>,
}

impl Default for RootConfig {
    fn default() -> Self {
        Self { allow: vec!["127.0.0.0/8".into(), "::1/128".into()], session_lifetime: None, webhook: None }
    }
}

/// Groups (LDAP DNs or names, OIDC claim values) that grant a role. The
/// highest matching role wins; users without a match cannot log in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct RoleMap {
    pub admin: Vec<String>,
    pub operator: Vec<String>,
    pub viewer: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DirectoryKind {
    /// Windows Active Directory or Samba AD.
    ActiveDirectory,
    /// OpenLDAP, 389 DS and other RFC 4519 directories.
    Openldap,
}

/// How group memberships are found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GroupLookup {
    /// The user's `memberOf` attribute (AD; OpenLDAP with the memberof overlay).
    MemberOf,
    /// Search `group_base` with `group_filter` (groupOfNames, posixGroup, …).
    Search,
    /// AD only: all groups including nested ones
    /// (`LDAP_MATCHING_RULE_IN_CHAIN`).
    Nested,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LdapConfig {
    pub kind: DirectoryKind,
    /// `ldaps://host:636` or `ldap://host:389`; several for failover.
    pub urls: Vec<String>,
    /// Upgrade `ldap://` connections with StartTLS.
    #[serde(default)]
    pub starttls: bool,
    /// Allow `ldap://` without StartTLS to other hosts than loopback:
    /// passwords then cross the network in clear text.
    #[serde(default)]
    pub allow_plaintext: bool,
    /// CA certificates (PEM) for the directory's TLS certificate; default:
    /// the system store.
    pub ca_file: Option<PathBuf>,
    /// Service account for searches; anonymous if missing.
    pub bind_dn: Option<String>,
    pub bind_password_file: Option<PathBuf>,
    /// Where users live.
    pub user_base: String,
    /// `{username}` is replaced by the escaped login name. Default:
    /// `(&(objectClass=user)(sAMAccountName={username}))` (AD),
    /// `(&(objectClass=inetOrgPerson)(uid={username}))` (OpenLDAP).
    pub user_filter: Option<String>,
    /// Default: `nested` (AD), `member-of` (OpenLDAP).
    pub group_lookup: Option<GroupLookup>,
    /// Base for `search`/`nested`; default: `user_base`.
    pub group_base: Option<String>,
    /// For `search`; `{dn}` and `{username}` are replaced. Default:
    /// `(|(member={dn})(uniqueMember={dn})(memberUid={username}))`.
    pub group_filter: Option<String>,
    pub roles: RoleMap,
    #[serde(default = "default_ldap_timeout")]
    pub timeout: String,
    /// How long a personal token's LDAP check is cached.
    #[serde(default = "default_ldap_cache")]
    pub cache: String,
}

fn default_ldap_timeout() -> String {
    "10s".into()
}

fn default_ldap_cache() -> String {
    "5m".into()
}

impl LdapConfig {
    pub fn user_filter(&self) -> &str {
        self.user_filter.as_deref().unwrap_or(match self.kind {
            DirectoryKind::ActiveDirectory => "(&(objectClass=user)(sAMAccountName={username}))",
            DirectoryKind::Openldap => "(&(objectClass=inetOrgPerson)(uid={username}))",
        })
    }

    pub fn group_lookup(&self) -> GroupLookup {
        self.group_lookup.unwrap_or(match self.kind {
            DirectoryKind::ActiveDirectory => GroupLookup::Nested,
            DirectoryKind::Openldap => GroupLookup::MemberOf,
        })
    }

    pub fn group_base(&self) -> &str {
        self.group_base.as_deref().unwrap_or(&self.user_base)
    }

    pub fn group_filter(&self) -> &str {
        self.group_filter.as_deref().unwrap_or("(|(member={dn})(uniqueMember={dn})(memberUid={username}))")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    /// Issuer URL; `<issuer>/.well-known/openid-configuration` must exist.
    pub issuer: String,
    pub client_id: String,
    /// Confidential clients; public clients use PKCE only.
    pub client_secret_file: Option<PathBuf>,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default = "default_username_claim")]
    pub username_claim: String,
    /// Claim with the groups or roles; dotted paths reach into objects
    /// (`realm_access.roles`).
    #[serde(default = "default_roles_claim")]
    pub roles_claim: String,
    pub roles: RoleMap,
    /// Label of the login button.
    #[serde(default = "default_display_name")]
    pub display_name: String,
    /// CA certificates (PEM) for the IdP; default: the system store.
    pub ca_file: Option<PathBuf>,
}

fn default_scopes() -> Vec<String> {
    vec!["openid".into(), "profile".into(), "email".into()]
}

fn default_username_claim() -> String {
    "preferred_username".into()
}

fn default_roles_claim() -> String {
    "groups".into()
}

fn default_display_name() -> String {
    "Single sign-on".into()
}

fn duration(what: &str, s: &str) -> Result<std::time::Duration, String> {
    parse_duration(s).ok_or_else(|| format!("auth: invalid duration for {what}: {s:?}"))
}

impl AuthConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (what, v) in [
            ("session_lifetime", &self.session_lifetime),
            ("session_idle", &self.session_idle),
            ("max_token_lifetime", &self.max_token_lifetime),
            ("lockout", &self.lockout),
        ] {
            duration(what, v)?;
        }
        if let Some(v) = &self.root.session_lifetime {
            duration("root.session_lifetime", v)?;
        }
        if self.session_idle().is_zero() || self.session_lifetime().is_zero() {
            return Err("auth: session_idle and session_lifetime must be longer than 0".into());
        }
        for c in self.root.allow.iter().chain(&self.trusted_proxies) {
            Cidr::parse(c).map_err(|e| format!("auth: {e}"))?;
        }
        if let Some(u) = &self.public_url
            && !(u.starts_with("http://") || u.starts_with("https://"))
        {
            return Err(format!("auth: public_url must be an http(s) URL: {u:?}"));
        }
        if let Some(l) = &self.ldap {
            if l.urls.is_empty() {
                return Err("auth.ldap: urls is empty".into());
            }
            for u in &l.urls {
                if !(u.starts_with("ldap://") || u.starts_with("ldaps://")) {
                    return Err(format!("auth.ldap: URL must start with ldap:// or ldaps://: {u:?}"));
                }
                if l.starttls && u.starts_with("ldaps://") {
                    return Err("auth.ldap: starttls needs ldap:// URLs".into());
                }
                if u.starts_with("ldap://") && !l.starttls && !l.allow_plaintext && !is_loopback_url(u) {
                    return Err(format!(
                        "auth.ldap: {u} sends passwords in clear text; use ldaps://, starttls = true \
                         or allow_plaintext = true"
                    ));
                }
            }
            if l.bind_dn.is_some() != l.bind_password_file.is_some() {
                return Err("auth.ldap: bind_dn and bind_password_file go together".into());
            }
            if !l.user_filter().contains("{username}") {
                return Err("auth.ldap: user_filter must contain {username}".into());
            }
            if l.group_lookup() == GroupLookup::Nested && l.kind != DirectoryKind::ActiveDirectory {
                return Err("auth.ldap: group_lookup = \"nested\" needs kind = \"active-directory\"".into());
            }
            duration("ldap.timeout", &l.timeout)?;
            duration("ldap.cache", &l.cache)?;
            check_roles("auth.ldap", &l.roles)?;
        }
        if let Some(o) = &self.oidc {
            if self.public_url.is_none() {
                return Err("auth.oidc needs auth.public_url (for the redirect URI)".into());
            }
            if !o.issuer.starts_with("https://") && !o.issuer.starts_with("http://") {
                return Err(format!("auth.oidc: issuer must be an http(s) URL: {:?}", o.issuer));
            }
            if !o.scopes.iter().any(|s| s == "openid") {
                return Err("auth.oidc: scopes must include \"openid\"".into());
            }
            check_roles("auth.oidc", &o.roles)?;
        }
        Ok(())
    }

    pub fn session_lifetime(&self) -> std::time::Duration {
        parse_duration(&self.session_lifetime).unwrap_or_default()
    }
    pub fn session_idle(&self) -> std::time::Duration {
        parse_duration(&self.session_idle).unwrap_or_default()
    }
    pub fn max_token_lifetime(&self) -> std::time::Duration {
        parse_duration(&self.max_token_lifetime).unwrap_or_default()
    }
    pub fn lockout(&self) -> std::time::Duration {
        parse_duration(&self.lockout).unwrap_or_default()
    }
    pub fn root_session_lifetime(&self) -> std::time::Duration {
        self.root.session_lifetime.as_deref().and_then(parse_duration).unwrap_or_else(|| self.session_lifetime())
    }
    pub fn root_allow(&self) -> Vec<Cidr> {
        self.root.allow.iter().filter_map(|c| Cidr::parse(c).ok()).collect()
    }
    pub fn trusted_proxies(&self) -> Vec<Cidr> {
        self.trusted_proxies.iter().filter_map(|c| Cidr::parse(c).ok()).collect()
    }
}

fn check_roles(what: &str, r: &RoleMap) -> Result<(), String> {
    if r.admin.is_empty() && r.operator.is_empty() && r.viewer.is_empty() {
        return Err(format!("{what}: roles maps no group to a role; nobody could log in"));
    }
    Ok(())
}

/// Whether an `ldap://` URL names localhost or a loopback address.
fn is_loopback_url(url: &str) -> bool {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let hostport = rest.split('/').next().unwrap_or("");
    let host = match hostport.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => hostport.rsplit_once(':').map_or(hostport, |(h, _)| h),
    };
    host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Result<AuthConfig, String> {
        let c: AuthConfig = toml::from_str(s).map_err(|e| e.to_string())?;
        c.validate().map(|_| c)
    }

    #[test]
    fn defaults() {
        let c = parse("").unwrap();
        assert_eq!(c.session_lifetime().as_secs(), 12 * 3600);
        assert_eq!(c.session_idle().as_secs(), 8 * 3600, "staying logged in: 480 minutes");
        assert_eq!(c.root_session_lifetime().as_secs(), 12 * 3600, "root follows session_lifetime");
        let c = parse("session_idle = \"480min\"\n[root]\nsession_lifetime = \"15m\"\n").unwrap();
        assert_eq!(c.session_idle().as_secs(), 8 * 3600);
        assert_eq!(c.root_session_lifetime().as_secs(), 900);
        assert!(parse("session_idle = \"0m\"").is_err());
        assert!(c.root_allow()[0].contains("127.0.0.1".parse().unwrap()));
        assert!(c.ldap.is_none() && c.oidc.is_none());
    }

    #[test]
    fn ldap_presets() {
        let c = parse(
            r#"
            [ldap]
            kind = "active-directory"
            urls = ["ldaps://dc1.example.com"]
            bind_dn = "CN=svc,DC=example,DC=com"
            bind_password_file = "/etc/rustyrepo/ldap.pw"
            user_base = "DC=example,DC=com"
            roles = { admin = ["CN=rr-admins,OU=Groups,DC=example,DC=com"] }
            "#,
        )
        .unwrap();
        let l = c.ldap.unwrap();
        assert_eq!(l.group_lookup(), GroupLookup::Nested);
        assert!(l.user_filter().contains("sAMAccountName"));
        assert_eq!(l.group_base(), "DC=example,DC=com");

        let l: LdapConfig = toml::from_str(
            "kind = \"openldap\"\nurls = [\"ldap://x\"]\nuser_base = \"dc=x\"\nroles = { viewer = [\"g\"] }",
        )
        .unwrap();
        assert_eq!(l.group_lookup(), GroupLookup::MemberOf);
        assert!(l.user_filter().contains("uid={username}"));
    }

    #[test]
    fn rejects() {
        for bad in [
            "session_idle = \"1 hour\"",
            "root = { allow = [\"10.0.0.0/33\"] }",
            "[ldap]\nkind = \"openldap\"\nurls = [\"http://x\"]\nuser_base = \"dc=x\"\nroles = { viewer = [\"g\"] }",
            "[ldap]\nkind = \"openldap\"\nurls = [\"ldap://127.0.0.1\"]\nuser_base = \"dc=x\"\nroles = {}",
            "[ldap]\nkind = \"openldap\"\nurls = [\"ldap://127.0.0.1\"]\nuser_base = \"dc=x\"\ngroup_lookup = \"nested\"\nroles = { viewer = [\"g\"] }",
            "[ldap]\nkind = \"openldap\"\nurls = [\"ldaps://x\"]\nstarttls = true\nuser_base = \"dc=x\"\nroles = { viewer = [\"g\"] }",
            "[ldap]\nkind = \"openldap\"\nurls = [\"ldap://127.0.0.1\"]\nuser_base = \"dc=x\"\nbind_dn = \"cn=a\"\nroles = { viewer = [\"g\"] }",
            "[oidc]\nissuer = \"https://idp\"\nclient_id = \"rr\"\nroles = { admin = [\"a\"] }",
            "public_url = \"https://rr\"\n[oidc]\nissuer = \"https://idp\"\nclient_id = \"rr\"\nscopes = [\"profile\"]\nroles = { admin = [\"a\"] }",
        ] {
            assert!(parse(bad).is_err(), "accepted: {bad}");
        }
        // Clear-text LDAP only to loopback or when explicitly allowed.
        let ldap = |url: &str, extra: &str| {
            parse(&format!(
                "[ldap]\nkind = \"openldap\"\nurls = [\"{url}\"]\nuser_base = \"dc=x\"\n{extra}\nroles = {{ viewer = [\"g\"] }}"
            ))
        };
        assert!(ldap("ldap://ldap.example.com", "").unwrap_err().contains("clear text"));
        assert!(ldap("ldap://ldap.example.com", "starttls = true").is_ok());
        assert!(ldap("ldap://ldap.example.com", "allow_plaintext = true").is_ok());
        assert!(ldap("ldaps://ldap.example.com", "").is_ok());
        for local in ["ldap://127.0.0.1:389", "ldap://localhost", "ldap://[::1]:3389/"] {
            assert!(ldap(local, "").is_ok(), "{local}");
        }
        assert!(
            parse("public_url = \"https://rr\"\n[oidc]\nissuer = \"https://idp\"\nclient_id = \"rr\"\nroles = { admin = [\"a\"] }")
                .is_ok()
        );
    }
}
