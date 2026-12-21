//! LDAP login against real directories: OpenLDAP (memberOf overlay and
//! group search, StartTLS and LDAPS) and Samba AD (nested groups, disabled
//! accounts). Started by `tests/compat/auth.sh`, which sets the
//! environment; ignored by default:
//!
//! ```sh
//! tests/compat/auth.sh            # builds and starts the directories, runs the tests
//! ```

use rr_auth::Role;
use rr_auth::ldap::{Ldap, LdapError};
use rr_core::auth_config::LdapConfig;

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run tests/compat/auth.sh"))
}

fn ldap(toml: &str) -> Ldap {
    let cfg: LdapConfig = toml::from_str(toml).unwrap();
    Ldap::new(&cfg).unwrap()
}

fn openldap_member_of() -> Ldap {
    let pw = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(pw.path(), "admin-secret\n").unwrap();
    let (_, path) = pw.keep().unwrap();
    ldap(&format!(
        r#"
        kind = "openldap"
        urls = ["ldap://127.0.0.1:{}"]
        starttls = true
        ca_file = "{}"
        bind_dn = "cn=admin,dc=example,dc=org"
        bind_password_file = "{}"
        user_base = "ou=people,dc=example,dc=org"
        roles = {{ admin = ["rr-admins"], operator = ["rr-operators"], viewer = ["staff"] }}
        "#,
        env("RR_TEST_OPENLDAP_PORT"),
        env("RR_TEST_OPENLDAP_CA"),
        path.display()
    ))
}

#[tokio::test]
#[ignore = "needs tests/compat/auth.sh"]
async fn openldap_member_of_starttls() {
    let l = openldap_member_of();
    l.ready().await.unwrap();
    let role = |u: Option<rr_auth::ldap::LdapUser>| u.and_then(|u| u.role);
    assert_eq!(role(l.authenticate("alice", "alice-pw").await.unwrap()), Some(Role::Admin));
    assert_eq!(role(l.authenticate("bob", "bob-pw").await.unwrap()), Some(Role::Operator));
    assert_eq!(role(l.authenticate("carol", "carol-pw").await.unwrap()), Some(Role::Viewer));
    // Logged in, but no mapped group.
    let m = l.authenticate("mallory", "mallory-pw").await.unwrap().unwrap();
    assert_eq!((m.username.as_str(), m.role), ("mallory", None));
    // Wrong password, unknown user, filter injection, empty password.
    for (u, p) in [("alice", "wrong"), ("nobody", "x"), ("*", "alice-pw"), ("alice)(uid=*", "alice-pw"), ("alice", "")]
    {
        assert_eq!(l.authenticate(u, p).await.unwrap(), None, "{u}");
    }
    // Lookup without password (token re-validation).
    let b = l.lookup("bob").await.unwrap().unwrap();
    assert_eq!((b.dn.as_str(), b.role), ("uid=bob,ou=people,dc=example,dc=org", Some(Role::Operator)));
    assert_eq!(l.lookup("nobody").await.unwrap(), None);
}

#[tokio::test]
#[ignore = "needs tests/compat/auth.sh"]
async fn openldap_group_search_ldaps_anonymous() {
    let l = ldap(&format!(
        r#"
        kind = "openldap"
        urls = ["ldaps://127.0.0.1:1", "ldaps://localhost:{}"]
        ca_file = "{}"
        user_base = "dc=example,dc=org"
        group_lookup = "search"
        group_base = "ou=groups,dc=example,dc=org"
        group_filter = "(&(objectClass=groupOfNames)(member={{dn}}))"
        roles = {{ admin = ["cn=rr-admins,ou=groups,dc=example,dc=org"], viewer = ["CN=Staff, OU=Groups,DC=example,DC=org"] }}
        timeout = "3s"
        "#,
        env("RR_TEST_OPENLDAP_LDAPS_PORT"),
        env("RR_TEST_OPENLDAP_CA")
    ));
    // The first URL is unreachable: failover to the second.
    let a = l.authenticate("alice", "alice-pw").await.unwrap().unwrap();
    assert_eq!(a.role, Some(Role::Admin));
    assert_eq!(a.groups.len(), 2);
    // bob's operator group is not mapped here; staff gives viewer.
    assert_eq!(l.authenticate("bob", "bob-pw").await.unwrap().unwrap().role, Some(Role::Viewer));
}

#[tokio::test]
#[ignore = "needs tests/compat/auth.sh"]
async fn wrong_ca_is_refused() {
    let l = ldap(&format!(
        r#"
        kind = "openldap"
        urls = ["ldaps://localhost:{}"]
        ca_file = "{}"
        user_base = "dc=example,dc=org"
        roles = {{ admin = ["rr-admins"] }}
        "#,
        env("RR_TEST_OPENLDAP_LDAPS_PORT"),
        env("RR_TEST_SAMBA_CA")
    ));
    assert!(matches!(l.authenticate("alice", "alice-pw").await, Err(LdapError::Unavailable(_))));
}

fn samba(lookup: &str) -> Ldap {
    let pw = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(pw.path(), "Passw0rd-svc-rr!").unwrap();
    let (_, path) = pw.keep().unwrap();
    ldap(&format!(
        r#"
        kind = "active-directory"
        urls = ["ldaps://localhost:{}"]
        ca_file = "{}"
        bind_dn = "CN=svc-rr,CN=Users,DC=example,DC=test"
        bind_password_file = "{}"
        user_base = "DC=example,DC=test"
        {lookup}
        roles = {{ admin = ["CN=rr-admins,CN=Users,DC=example,DC=test"], operator = ["rr-operators"] }}
        "#,
        env("RR_TEST_SAMBA_LDAPS_PORT"),
        env("RR_TEST_SAMBA_CA"),
        path.display()
    ))
}

#[tokio::test]
#[ignore = "needs tests/compat/auth.sh"]
async fn samba_ad_nested_groups() {
    let l = samba("");
    // dave is in it-staff, which is in rr-admins.
    let d = l.authenticate("DAVE", "Passw0rd-dave!").await.unwrap().unwrap();
    assert_eq!((d.username.as_str(), d.role), ("dave", Some(Role::Admin)));
    assert!(d.groups.iter().any(|g| g.starts_with("CN=it-staff")), "{:?}", d.groups);
    assert_eq!(l.authenticate("erin", "Passw0rd-erin!").await.unwrap().unwrap().role, Some(Role::Operator));
    assert_eq!(l.authenticate("grace", "Passw0rd-grace!").await.unwrap().unwrap().role, None);
    // Disabled account with the right password, wrong password.
    assert_eq!(l.authenticate("frank", "Passw0rd-frank!").await.unwrap(), None);
    assert_eq!(l.lookup("frank").await.unwrap(), None);
    assert_eq!(l.authenticate("dave", "wrong").await.unwrap(), None);

    // memberOf alone does not see the nested membership.
    let flat = samba("group_lookup = \"member-of\"");
    assert_eq!(flat.authenticate("dave", "Passw0rd-dave!").await.unwrap().unwrap().role, None);
    assert_eq!(flat.authenticate("erin", "Passw0rd-erin!").await.unwrap().unwrap().role, Some(Role::Operator));
}

#[tokio::test]
#[ignore = "needs tests/compat/auth.sh"]
async fn wrong_service_password_is_a_configuration_error() {
    let pw = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(pw.path(), "wrong").unwrap();
    let l = ldap(&format!(
        r#"
        kind = "active-directory"
        urls = ["ldaps://localhost:{}"]
        ca_file = "{}"
        bind_dn = "CN=svc-rr,CN=Users,DC=example,DC=test"
        bind_password_file = "{}"
        user_base = "DC=example,DC=test"
        roles = {{ admin = ["rr-admins"] }}
        "#,
        env("RR_TEST_SAMBA_LDAPS_PORT"),
        env("RR_TEST_SAMBA_CA"),
        pw.path().display()
    ));
    assert!(matches!(l.authenticate("dave", "Passw0rd-dave!").await, Err(LdapError::Config(_))));
}
