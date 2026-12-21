# Authentication and authorisation

This guide covers who can log in to the admin listener (web UI and REST API)
and to the content listener, and what each identity may do. Settings live in
the `auth` mapping of the configuration, a directory of YAML files
(`/etc/rustyrepo/conf.d`); put them into a file of their own, for example
`20-auth.yaml`. They take effect with `rustyrepo reload`, without a restart.
The [admin guide](admin-guide.md) covers installation, the configuration
directory and the rest of the configuration. The [API reference](api.md)
lists every route with its required role. [Security notes](security.md)
describes the threat model.

## Overview

| Identity | Logs in with | Principal name | Role from |
|---|---|---|---|
| Break-glass `root` | password, only from `auth.root.allow` | `root` | always `admin` |
| LDAP user | user name and password (web UI, `rustyrepo login`) | `ldap:alice` | group membership, checked at every login |
| OIDC user | identity provider (browser, `rustyrepo login --oidc`) | `oidc:alice` | a claim in the ID token, checked at every login |
| Service account | API token (`rustyrepo token create`) | `token:ci` | fixed when the token is created |
| Content user | HTTP basic auth on the content listener only | – | no role; only publication access |

User roles are not stored. LDAP and OIDC users get their role from their
groups each time they log in. A user whose groups map to no role cannot log
in. When that happens, rustyrepo also ends the user's sessions and deletes
their personal tokens.

The principal name appears in the audit log, in `rustyrepo session list` and
in `rustyrepo token list`. `rustyrepo session end` takes it as its argument.

## Roles

There are three roles. Each one includes the roles below it.

| Role | May |
|---|---|
| `viewer` | Read status, remotes (secrets are shown as `<redacted>`), repositories, snapshots and diffs, closure reports, uploads, publications, jobs and job logs, and public signing keys. |
| `operator` | Everything a viewer may, plus: start syncs, upload and remove packages, promote a snapshot (`PUT /api/v1/publications/{path}`), cancel jobs, run gc and verify, read the disk usage report, test a remote and recheck its skipped packages. |
| `admin` | Everything: `apply` and `export`; delete remotes, repositories, snapshots and publications; generate and delete signing keys; read the audit log; manage service tokens, content users and sessions. |

The role enum is in `crates/rr-auth/src/lib.rs`. The route table, with one
access level per route, is `ROUTES` in `crates/rr-web/src/api.rs`. A route
that is missing from the table needs `admin`. Some routes have their own
access level:

- Public, no credentials: `GET /api/v1/auth/providers`, `POST
  /api/v1/auth/login`, the OIDC login, callback and device routes, and `GET
  /api/v1/openapi.json`.
- Any authenticated principal: `GET /api/v1/auth/me` and `POST
  /api/v1/auth/logout`.
- LDAP and OIDC users only (not root, not service tokens): the personal token
  routes `/api/v1/auth/tokens`.

`/healthz`, `/readyz`, `/metrics` and the static files of the web UI (`/ui/`)
need no login. The UI only calls the API with the user's session, so it can
do no more than the user's role allows.

## Common settings

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  public_url: https://rustyrepo.example.com  # the admin listener as browsers see it; needed for OIDC
  session_idle: 8h               # a login ends after this long without a request
  session_lifetime: 12h          # absolute lifetime of a web session
  secure_cookies: true           # set false only for plain HTTP on a host other than localhost
  max_token_lifetime: 90d        # the longest lifetime of a personal token
  max_failures: 5                # failed password logins before a lockout
  lockout: 15m                   # the longest lockout; the lockout doubles with every further failure
  trusted_proxies: [10.0.0.5/32] # reverse proxies whose X-Forwarded-For is used
```

The values shown are the defaults, except `public_url` and
`trusted_proxies`. Durations take a number and a unit (`s`, `m` or `min`,
`h`, `d`, `w`), for example `90s`, `15m`, `480min`, `12h` or `90d`.
`rustyrepo config check` rejects invalid values.

**Staying logged in.** `session_idle` decides how long a user stays logged
in without using the web UI: the default `8h` (480 minutes) covers a working
day. `session_lifetime` is the upper limit whatever the activity. See
[Web UI sessions](#web-ui-sessions).

**Applying changes.** After a change run `rustyrepo reload` (or
`systemctl reload rustyrepo`). It validates the configuration first and
leaves the daemon alone if it is invalid. All `auth` settings, including
LDAP and OIDC, take effect without a restart; sessions, failed-login
counters and logins in progress are kept.

**Lockout.** Failed password logins (root and LDAP) are counted per user name
and per source address. After `max_failures` failures the key is locked for
1 s, and each further failure doubles the lockout, up to `lockout`. A
successful login clears the count. The counters are kept in memory, so a
restart clears them (a reload does not). A locked login gets HTTP 429 with
`Retry-After`, and the attempt is written to the audit log as
`auth.login.locked`.

**Reverse proxies.** If the admin listener is behind a proxy, list the proxy
in `trusted_proxies`. Without it, every client appears to come from the
proxy's address. That affects the root network check, the lockout and the
audit log. With it, rustyrepo uses the last address in `X-Forwarded-For` that
is not a trusted proxy. The content listener does not read `X-Forwarded-For`
(see [Basic auth on the content listener](#basic-auth-on-the-content-listener)).

## The break-glass account `root`

`root` always exists and always has the `admin` role. Use it when LDAP or the
identity provider is down or misconfigured, and to set up the first service
token or role mapping.

- **Password.** Set it on the server with direct access to the database. No
  API can change it.

  ```sh
  sudo rustyrepo root reset-password        # prompts twice; at least 12 characters
  printf '%s\n' "$PW" | rustyrepo root reset-password   # one line from stdin
  ```

  The command also ends all root sessions. `rustyrepo init` asks for a
  password when it runs on a terminal. The `.deb` and `.rpm` packages do not
  set one, so run `reset-password` after installing. The container image sets
  the password at every start from the file named in
  `RUSTYREPO_ROOT_PASSWORD_FILE`. When run as root, local commands switch to
  the owner of the data directory (through `setpriv`).
- **Source networks.** Root can log in only from `auth.root.allow` (default
  `127.0.0.0/8` and `::1/128`). The check runs at login and again on every
  request of a root session. `GET /api/v1/auth/providers` tells the login page
  whether to offer root to this client.
- **Sessions.** Root sessions follow `auth.session_lifetime` and
  `auth.session_idle` like every other session. Set
  `auth.root.session_lifetime` to give root a shorter absolute lifetime, for
  example `15m`; [security.md](security.md) recommends that for production.
- **No tokens.** Root cannot create personal tokens. `rustyrepo login -u root`
  is refused.
- **Alerts.** Every attempt, successful or not, is logged at WARN level and
  written to the audit log (`root.login` or `root.login.failed`). Root logins
  of the last 24 hours show as a warning on the dashboard. With a webhook
  configured, every attempt also POSTs a JSON document to it:
  `{"event": "root_login", "success": …, "reason": …, "ip": …, "at": <unix
  time>, "host": <admin listen address>}`.

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  root:
    allow: [127.0.0.0/8, "::1/128", 192.0.2.0/28]   # loopback plus an admin network
    session_lifetime: 15m
    webhook: https://alerts.example.com/hooks/rustyrepo
```

If you reach the admin listener through an SSH tunnel, the client address is
loopback and the default `allow` is enough.

Failed root logins from addresses outside `allow` count only against that
source address, not against the user name `root`: nobody outside the allowed
networks can lock root out. Failures from allowed addresses count against
both. A restart of the daemon clears all lockouts.

## LDAP

The login flow:

1. Bind as the service account (`bind_dn`), or anonymously if `bind_dn` is
   not set.
2. Search `user_base` with `user_filter`.
3. Collect the user's groups.
4. Bind as the user with the password they entered.

The URLs in `urls` are tried in order until one connects. Values inserted
into filters are escaped (RFC 4515). Empty passwords are refused. In Active
Directory, accounts with the disabled flag in `userAccountControl` cannot log
in. The principal name is the user's `sAMAccountName` (AD) or `uid`
(OpenLDAP) in lower case.

| Key | Default | Meaning |
|---|---|---|
| `kind` | required | `active-directory` (Windows AD, Samba AD) or `openldap` (OpenLDAP, 389 DS and other RFC 4519 directories) |
| `urls` | required | `ldaps://host[:636]` or `ldap://host[:389]`; give several for failover |
| `starttls` | `false` | upgrade `ldap://` connections with StartTLS (not allowed with `ldaps://`) |
| `allow_plaintext` | `false` | allow `ldap://` without StartTLS to hosts other than loopback (passwords in clear text) |
| `ca_file` | system store | PEM file with the CA certificates of the directory |
| `bind_dn`, `bind_password_file` | anonymous | service account; set both or neither. The file holds the password on one line |
| `user_base` | required | where users are searched (subtree) |
| `user_filter` | AD: `(&(objectClass=user)(sAMAccountName={username}))`; OpenLDAP: `(&(objectClass=inetOrgPerson)(uid={username}))` | must contain `{username}` |
| `group_lookup` | AD: `nested`; OpenLDAP: `member-of` | `member-of`, `search` or `nested` (see below) |
| `group_base` | `user_base` | where groups are searched (`search`, `nested`) |
| `group_filter` | `(\|(member={dn})(uniqueMember={dn})(memberUid={username}))` | for `search`; `{dn}` and `{username}` are replaced |
| `roles` | required | `admin`, `operator`, `viewer`: lists of groups |
| `timeout` | `10s` | connect and operation timeout |
| `cache` | `5m` | how long the directory lookup for a personal token is cached |

**Group lookup.**

- `member-of` reads the user's `memberOf` attribute. This gives direct
  memberships only. OpenLDAP needs the `memberof` overlay for it.
- `search` searches `group_base` with `group_filter`. Use it for
  `groupOfNames`, `groupOfUniqueNames` and `posixGroup` without the overlay.
- `nested` works with `kind: active-directory` only. It finds all groups,
  nested ones included, with the AD matching rule `LDAP_MATCHING_RULE_IN_CHAIN`
  (`member:1.2.840.113556.1.4.1941:=`). Only groups below `group_base` are
  found, so in large directories point `group_base` at the OU that holds the
  rustyrepo groups. That also makes the query cheaper.

**Group-to-role mapping.** Each entry in `roles` is either a full DN or a
plain name:

- A full DN (it contains `=`) is compared to the group DN case-insensitively,
  ignoring blanks around `,` and `=`.
- A plain name is compared to the first RDN value, case-insensitively.
  `rr-admins` matches `CN=rr-admins,OU=Groups,DC=example,DC=com`.

The highest matching role wins. Plain names are shorter but also match a
group with the same CN in any other OU. Use full DNs if people you do not
fully trust can create groups in your directory.

**TLS.** Use `ldaps://` or `starttls: true`. A plain `ldap://` URL without
StartTLS sends the service account password and user passwords unencrypted;
rustyrepo refuses it unless the host is a loopback address or you set
`allow_plaintext: true`.
Certificates are verified with rustls:

- The certificate must name the host in `subjectAltName`. rustls does not
  fall back to the CN.
- `ca_file` must contain the CA that issued the certificate, not a
  self-signed server certificate.
- A wrong CA makes the directory "unavailable": the login gets HTTP 503, and
  `rustyrepo auth test-ldap` prints the TLS error.

Store the bind password readable only by root and the service group:

```sh
install -m 0640 -o root -g rustyrepo /dev/null /etc/rustyrepo/ldap.pw
printf '%s\n' 'S3rvice-Pa55word' > /etc/rustyrepo/ldap.pw
```

### Samba AD

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  ldap:
    kind: active-directory
    urls: [ldaps://dc1.example.com, ldaps://dc2.example.com]
    ca_file: /etc/rustyrepo/samba-ca.pem
    bind_dn: CN=svc-rustyrepo,CN=Users,DC=example,DC=com
    bind_password_file: /etc/rustyrepo/ldap.pw
    user_base: DC=example,DC=com
    # group_lookup defaults to nested
    roles:
      admin: ["CN=rr-admins,OU=Groups,DC=example,DC=com"]
      operator: ["CN=rr-operators,OU=Groups,DC=example,DC=com"]
      viewer: ["CN=rr-viewers,OU=Groups,DC=example,DC=com"]
```

By default (`ldap server require strong auth = yes`), Samba refuses simple
binds over unencrypted `ldap://`, so use LDAPS or StartTLS. Samba can create
its own TLS certificate, but that certificate may lack a `subjectAltName`. In
that case, issue a certificate from your own CA and set `tls keyfile`, `tls
certfile` and `tls cafile` in `smb.conf`, as `tests/compat/auth/samba/setup.sh`
does. The test suite runs this configuration against a Samba AD DC: nested
groups, a disabled account and a wrong service password
(`crates/rr-auth/tests/compat_ldap.rs`).

### Windows Active Directory

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  ldap:
    kind: active-directory
    urls: ["ldaps://dc1.example.com:636", "ldaps://dc2.example.com:636"]
    ca_file: /etc/rustyrepo/example-root-ca.pem   # the enterprise root CA, Base-64 (PEM) export
    bind_dn: CN=svc-rustyrepo,OU=Service Accounts,DC=example,DC=com
    bind_password_file: /etc/rustyrepo/ldap.pw
    user_base: OU=Staff,DC=example,DC=com
    user_filter: "(&(objectCategory=person)(objectClass=user)(sAMAccountName={username}))"
    group_lookup: nested
    group_base: OU=Groups,DC=example,DC=com
    timeout: 5s
    roles:
      admin: ["CN=rustyrepo-admins,OU=Groups,DC=example,DC=com"]
      operator: ["CN=rustyrepo-operators,OU=Groups,DC=example,DC=com"]
      viewer: ["CN=rustyrepo-viewers,OU=Groups,DC=example,DC=com"]
```

- Users log in with their `sAMAccountName` (`alice`), not `EXAMPLE\alice`. To
  also accept the UPN, use `user_filter: "(&(objectCategory=person)(objectClass=user)(|(sAMAccountName={username})(userPrincipalName={username})))"`.
  The principal is always the lower-case `sAMAccountName`.
- LDAPS needs a domain controller certificate, for example from AD Certificate
  Services. Export the issuing root CA as "Base-64 encoded X.509" for
  `ca_file`. If the domain enforces LDAP signing or channel binding, simple
  binds only work over TLS. rustyrepo always uses simple binds, never Kerberos
  or NTLM.
- `nested` resolves nested groups (a user in `it-staff`, which is a member of
  `rustyrepo-admins`, gets `admin`). `member-of` sees direct memberships only.
- The user search must return exactly one entry. If it finds several (for
  example in multi-domain setups), the login fails with "refine user_filter".

Windows AD itself is not covered by the automated tests. Samba AD speaks the
same LDAP dialect and is tested. A manual test against Windows AD is planned
before 1.0.

### OpenLDAP

With the `memberof` overlay:

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  ldap:
    kind: openldap
    urls: [ldap://ldap1.example.org, ldap://ldap2.example.org]
    starttls: true
    ca_file: /etc/rustyrepo/ldap-ca.pem
    bind_dn: cn=rustyrepo,ou=services,dc=example,dc=org
    bind_password_file: /etc/rustyrepo/ldap.pw
    user_base: ou=people,dc=example,dc=org
    # group_lookup defaults to member-of
    roles:
      admin: ["cn=rr-admins,ou=groups,dc=example,dc=org"]
      operator: ["cn=rr-operators,ou=groups,dc=example,dc=org"]
      viewer: ["cn=staff,ou=groups,dc=example,dc=org"]
```

Without the overlay, search the groups instead. For `groupOfNames`:

```yaml
auth:
  ldap:
    # ... as above, plus:
    group_lookup: search
    group_base: ou=groups,dc=example,dc=org
    group_filter: "(&(objectClass=groupOfNames)(member={dn}))"
```

For `posixGroup` (members listed by `memberUid`), use `group_filter:
"(&(objectClass=posixGroup)(memberUid={username}))"`. Nested groups are not
resolved for OpenLDAP. `group_lookup: nested` is refused there.

## OIDC

rustyrepo is an OpenID Connect relying party. It supports:

- discovery at `<issuer>/.well-known/openid-configuration`;
- the Authorization Code flow with PKCE (S256), `state` (bound to the browser
  by a short-lived cookie) and `nonce`;
- ID token signature checks with RS256/384/512, PS256/384/512, ES256/384 or
  EdDSA;
- `iss`, `aud`, `azp`, `exp` and `iat` checks, with 60 s leeway;
- a refetch of the provider's keys when it rotates its signing key;
- the device authorization grant (with PKCE) for `rustyrepo login --oidc`;
- RP-initiated logout.

Rustyrepo caches the provider metadata for an hour. If the provider cannot be
reached, OIDC logins fail with HTTP 503. Root, LDAP and tokens keep working.

| Key | Default | Meaning |
|---|---|---|
| `issuer` | required | issuer URL; must equal the `issuer` in the discovery document (a trailing `/` is ignored) |
| `client_id` | required | |
| `client_secret_file` | none | for confidential clients; without it the client is public and relies on PKCE |
| `scopes` | `[openid, profile, email]` | must contain `openid` |
| `username_claim` | `preferred_username` | the principal becomes `oidc:<value>`; falls back to `sub` |
| `roles_claim` | `groups` | claim with group or role names; dotted paths reach into objects (`realm_access.roles`) |
| `roles` | required | `admin`, `operator`, `viewer`: lists of claim values |
| `display_name` | `Single sign-on` | label of the login button |
| `ca_file` | system store | PEM file with CA certificates for the provider |

`auth.public_url` is required with OIDC. Register these URLs at the provider:

- **Redirect URI:** `<public_url>/api/v1/auth/oidc/callback`, for example
  `https://rustyrepo.example.com/api/v1/auth/oidc/callback`.
- **Post-logout redirect URI:** `<public_url>/`, if users should return to
  rustyrepo after logging out at the provider.

`rustyrepo auth test-oidc` prints the redirect URI that rustyrepo will send.

**Role claim.** Rustyrepo reads the claim named by `roles_claim` from the ID
token. If the claim is missing from the ID token, it calls the userinfo
endpoint and reads the claim from there. The claim may be a string or an array
of strings. Values are compared exactly, except that a leading `/` is ignored
(`rr-admins` matches Keycloak's group path `/rr-admins`, but not
`/team/rr-admins`). The highest matching role wins. A user with no matching
value gets HTTP 403, and the denied login and the groups received are written
to the audit log (`auth.login.denied`).

**Principal name.** The default `username_claim` is `preferred_username`.
Some providers let users change it (Microsoft documents it as mutable).
Sessions and personal tokens belong to `oidc:<value>`, so a renamed user gets
a new principal. Use an immutable claim (`sub`, or `oid` for Entra ID) if
that matters more than readable names in the audit log.

### Keycloak

Client settings (Keycloak 26):

- Client ID `rustyrepo`. Client authentication on (confidential) or off
  (public). Standard flow on.
- To allow `rustyrepo login --oidc`, turn on "OAuth 2.0 Device Authorization
  Grant".
- Valid redirect URIs:
  `https://rustyrepo.example.com/api/v1/auth/oidc/callback`. Valid post
  logout redirect URIs: `https://rustyrepo.example.com/`.
- Advanced → "Proof Key for Code Exchange Code Challenge Method": `S256`
  (optional; rustyrepo always sends PKCE).
- Client scopes → dedicated scope → add a mapper "Group Membership" with
  token claim name `groups` and "Add to ID token" on. With "Full group path"
  on, the values look like `/rr-admins`.

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  public_url: https://rustyrepo.example.com
  oidc:
    issuer: https://sso.example.com/realms/example
    client_id: rustyrepo
    client_secret_file: /etc/rustyrepo/oidc.secret
    roles_claim: groups
    roles:
      admin: [/rr-admins]
      operator: [/rr-operators]
      viewer: [/rr-viewers]
    display_name: Example SSO
```

To use realm roles instead of groups, set `roles_claim:
realm_access.roles`. For client roles, use
`resource_access.rustyrepo.roles`. Make sure the roles mapper adds the claim
to the ID token or to userinfo. This configuration runs in the test suite
against Keycloak 26: browser login through the real login form, device login,
and logout (`tests/compat/auth/keycloak/rustyrepo-realm.json`,
`crates/rr-web/tests/compat_auth.rs`).

### Microsoft Entra ID

App registration:

- Platform "Web", redirect URI
  `https://rustyrepo.example.com/api/v1/auth/oidc/callback`. Entra ID accepts
  plain `http` only for `localhost`.
- Create a client secret and write it to `client_secret_file`.
- Prefer **app roles** to group claims. Define app roles (for example
  `Rustyrepo.Admin`, `Rustyrepo.Operator`, `Rustyrepo.Viewer`) and assign
  users or groups to them under Enterprise applications. They arrive in the
  `roles` claim of the ID token.
- Group claims ("Token configuration → Add groups claim") contain group
  **object IDs**, not names. If a user is in too many groups, Entra ID leaves
  the claim out of the token (group overage), and its userinfo endpoint does
  not return groups either, so that user gets no role.
- For `rustyrepo login --oidc`, set "Allow public client flows" to yes.

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  public_url: https://rustyrepo.example.com
  oidc:
    issuer: https://login.microsoftonline.com/00000000-0000-0000-0000-000000000000/v2.0
    client_id: 11111111-1111-1111-1111-111111111111
    client_secret_file: /etc/rustyrepo/oidc.secret
    roles_claim: roles
    roles:
      admin: [Rustyrepo.Admin]
      operator: [Rustyrepo.Operator]
      viewer: [Rustyrepo.Viewer]
    display_name: Microsoft
```

Use the tenant ID in `issuer`. The multi-tenant endpoints (`common`,
`organizations`) publish an issuer template that never equals the configured
URL, so discovery fails with "provider issuer … differs from the configured
…". To use object IDs from the groups claim instead of app roles, set
`roles_claim: groups` and list the object IDs under `roles`.

Entra ID is not part of the automated tests. The settings above follow the
OIDC standard features that rustyrepo uses. Check them with `rustyrepo auth
test-oidc` and a test login before you rely on them.

### Other providers

Any provider that supports discovery, the Authorization Code flow and one of
the signature algorithms above should work. Device login needs a
`device_authorization_endpoint` in the discovery document. Without one,
`rustyrepo login --oidc` fails with "the identity provider does not support
device login". OIDC users can then create a personal token in the web UI
instead (see [Personal tokens](#personal-tokens)).

### Logout

`POST /api/v1/auth/logout` ends the rustyrepo session. For OIDC sessions, the
response contains a `logout_url` at the provider (`end_session_endpoint` with
`id_token_hint` and `post_logout_redirect_uri = <public_url>/`), and the web
UI follows it.

## API tokens

Tokens are sent as `Authorization: Bearer rr_…`. They are random (256 bits),
shown once, and stored only as a SHA-256 hash. Every use updates `last_used`.
Expired tokens stop working at once and are purged a week later.

### Service accounts

Service accounts are for automation (CI, cron on other hosts). They have no
password and no login, only a token with a fixed role:

```sh
rustyrepo token create ci-upload --role operator --repo vendor-el9 --repo vendor-el8 --expires 90d
rustyrepo token list
rustyrepo token delete ci-upload        # by name (service tokens)
rustyrepo token delete --id 17          # any token, also personal ones
```

- `--role` is required. `--repo` (repeatable) limits the token to those
  repositories. `--expires` sets a lifetime; without it the token never
  expires, and `max_token_lifetime` does not apply to service tokens.
- A token limited by `--repo` may only call routes below
  `/api/v1/repositories/{name}`, `/api/v1/snapshots/{id}` and
  `/api/v1/jobs/{id}` that belong to its repositories, plus `GET
  /api/v1/status`, `/api/v1/openapi.json` and `/api/v1/auth/me`. Everything
  else gets HTTP 403, including listing repositories and promotion
  (`/api/v1/publications/…`).
- Use the token with the CLI or any HTTP client:

  ```sh
  export RUSTYREPO_SERVER=https://rustyrepo.example.com
  export RUSTYREPO_TOKEN=rr_0123…        # from a CI secret
  rustyrepo upload vendor-el9 build/*.rpm
  curl -H "Authorization: Bearer $RUSTYREPO_TOKEN" "$RUSTYREPO_SERVER/api/v1/status"
  ```

Admins can also create and delete tokens with `POST /api/v1/tokens` and
`DELETE /api/v1/tokens/{id}`, and under *Access* in the web UI.

### Personal tokens

LDAP and OIDC users can hold personal tokens. A personal token always
expires, its role is at most the user's role, and its principal is the user.

**From `rustyrepo login`.** The token is stored per server in
`~/.config/rustyrepo/credentials.json` (or under `$XDG_CONFIG_HOME`), mode
0600:

```sh
export RUSTYREPO_SERVER=https://rustyrepo.example.com
rustyrepo login -u alice                 # LDAP password; the user name defaults to $USER
rustyrepo login -u alice --expires 7d    # longer than the default
rustyrepo login --oidc                   # device login: open the URL shown and confirm the code
rustyrepo status                         # later commands use the stored token
rustyrepo logout                         # deletes the token on the server and locally
```

- The default lifetime is `session_lifetime`. `--expires` can extend it up to
  `max_token_lifetime`. With `--oidc`, `--expires` is ignored and the token
  lasts `session_lifetime`.
- `--name` (default `cli`) names the token. A new login with the same name
  replaces the previous token, so each machine can keep its own (`--name
  laptop`).
- `RUSTYREPO_TOKEN` takes precedence over the stored token.

**From the web UI.** Under *My account*, LDAP and OIDC users can create
tokens (`POST /api/v1/auth/tokens`). The default lifetime is 30 days, capped
at `max_token_lifetime`. The role can be lowered (for example a `viewer`
token for an admin). For OIDC providers without device login, this is the
way to get a token for the CLI.

**Re-validation.** Tokens are checked differently depending on how the user
logs in:

- **LDAP:** each use looks the user up in the directory, cached for
  `auth.ldap.cache`. If the user was deleted or disabled, or lost all mapped
  groups, the token is refused. The effective role is the lower of the
  token's role and the user's current role. If the directory is unreachable,
  the token gets HTTP 503 (fail closed).
- **OIDC:** tokens are not checked against the provider. They stay valid
  until they expire, until the user next logs in without a mapped group (all
  their tokens are then deleted), or until an admin revokes them with
  `rustyrepo session end oidc:<name>`. Keep `max_token_lifetime` short if you
  rely on OIDC group changes taking effect.
- If the login method of a token's owner is removed from the configuration,
  the token stops working.

## Web UI sessions

A login in the browser (root, LDAP or OIDC) creates a server-side session:

- The `rr_session` cookie is `HttpOnly`, `SameSite=Lax`, `Path=/` and
  `Secure` (unless `secure_cookies: false`). Only a SHA-256 hash of the
  session ID is stored.
- A session ends after `auth.session_idle` without a request (default `8h`),
  and at the latest `auth.session_lifetime` after the login (default `12h`;
  for root `auth.root.session_lifetime`, if that is set).
- Both can be changed with `rustyrepo reload`. Sessions that exist at that
  moment keep the absolute end they got at login; the idle timeout applies
  to them as newly configured.
- Requests with a session cookie that change state (anything except GET, HEAD
  and OPTIONS) must send the session's CSRF token in the `X-CSRF-Token`
  header. The token is in the login response and in `GET /api/v1/auth/me`.
  Bearer-token requests need no CSRF token.
- The role is fixed when the session starts. Group changes take effect at the
  next login. To cut access off at once, end the user's sessions.

```sh
rustyrepo session list                  # principal, role, address, start, last request, expiry
rustyrepo session end ldap:bob          # ends bob's sessions and deletes his personal tokens
rustyrepo session end root
```

The API has `GET /api/v1/sessions` and `DELETE /api/v1/sessions?principal=…`
(admin), and the web UI has the same under *Access*.

## Basic auth on the content listener

The content listener has no login of its own. A publication can be limited
to client networks, to content users (HTTP basic auth), or to both:

```yaml
# /etc/rustyrepo/conf.d/60-vendor-el9.yaml
repositories:
  vendor-el9:
    # …
    publications:
      - path: vendor/el9
        follow: latest
        access:
          allow: [10.0.0.0/8, "2001:db8::/32"]
          users: [build, qa]
```

If both lists are set, a client must pass both checks. The rule of the
longest matching publication path applies to everything below it. See the
[admin guide](admin-guide.md) for publications in general.

Content users are separate from LDAP and OIDC users, and their passwords are
hashed with argon2id:

```sh
rustyrepo content-user set build        # prompts, or reads one line from stdin; at least 8 characters
rustyrepo content-user list
rustyrepo content-user delete build
```

The daemon picks up changes made by the local CLI within 30 seconds. Changes
made through the API (`PUT`/`DELETE /api/v1/content-users/{name}`, admin)
take effect at once. Clients pass the credentials in the repository URL or
in their own credential files (dnf `username`/`password`, apt `auth.conf`).
See [vendor repositories](vendor-repositories.md) for client configuration.

- Basic auth sends the password with every request. Enable TLS on the
  content listener (`content.tls`) or put it behind a TLS proxy.
- `allow` checks the TCP peer address. The content listener ignores
  `X-Forwarded-For` and `trusted_proxies`, so behind a reverse proxy every
  client appears to come from the proxy. Enforce network limits at the
  proxy in that case.

## Checking a configuration

```sh
rustyrepo config check                  # validates the files in conf.d, prints the merged configuration
rustyrepo auth test-ldap alice          # looks alice up: DN, groups, resulting role
rustyrepo auth test-ldap alice --password   # also checks her password (prompted)
rustyrepo auth test-oidc                # loads the discovery document, prints the redirect URI and an authorization URL
```

`config check` catches:

- invalid durations and CIDRs;
- LDAP URLs without `ldap://` or `ldaps://`;
- `starttls` with `ldaps://`;
- `bind_dn` without `bind_password_file`;
- a `user_filter` without `{username}`;
- `nested` outside Active Directory;
- an `oidc` mapping without `public_url`;
- `scopes` without `openid`;
- a `roles` mapping that maps nothing.

The `auth` commands read the configuration (the directory given with `-c`,
default `/etc/rustyrepo/conf.d`) and talk to the directory or provider
directly. The daemon does not need to run. Run them as a user who can read
`bind_password_file` and `client_secret_file`.

Common errors:

| Message | Cause |
|---|---|
| `service account bind at …: result code 49` | wrong `bind_dn` or password |
| `directory unavailable: …` | network, TLS (wrong CA, host name not in the certificate) or timeout |
| `N entries match user …; refine user_filter` | the user search is ambiguous |
| `role none: no group is mapped` | the groups shown match nothing in `roles` |
| `provider issuer … differs from the configured …` | `issuer` does not match the discovery document exactly |
| `id_token: not issued for this client` | `client_id` is not in the token's `aud` |
