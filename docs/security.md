# Security notes

Notes for operators. They describe what rustyrepo protects against, how, and
what is left to you. [Authentication](auth.md) covers logins, roles and
tokens. The [admin guide](admin-guide.md) covers installation and
configuration. [Vendor repositories](vendor-repositories.md) covers client
configuration with your signing key.

## Threat model

**Assets**

- **The integrity of published repositories.** Clients install what
  rustyrepo publishes, often as root. This is the main asset.
- **Signing keys.** Clients trust whatever these keys sign.
- **Upstream credentials:** vendor passwords and tokens, TLS client keys and
  SSH keys.
- **The admin API.** Anyone with admin access can change repositories and
  what gets signed.
- **The confidentiality of restricted publications.**

**Actors and trust boundaries**

| Actor | Trusted? | Reaches |
|---|---|---|
| Upstream servers, mirrors, mirror lists | No. They may be compromised or hostile. | the sync jobs (HTTP, rsync, SSH) |
| Clients of the content listener | No | `GET`/`HEAD` on publications |
| Network between all parties | No | everything without TLS |
| Users of the admin listener | Partly. Limited to their role. | REST API, web UI |
| Admins | Yes, within the API | everything the API offers |
| Identity provider, LDAP directory | Yes, for identity and group membership | login decisions |
| Local users of the host | No. Kept out by file permissions and the systemd sandbox. | files |
| `root` on the host | Fully trusted | everything, including the master key |

**In scope**

- Hostile upstream data (see [Hostile upstreams](#hostile-upstreams)).
- Unauthenticated network clients on both listeners.
- Users who try to act beyond their role.
- CSRF and login CSRF against the web UI.
- Theft of the database alone, without the master key.

**Out of scope**

- An upstream that serves validly signed but malicious packages. Rustyrepo
  checks provenance, not intent.
- Compromise of the host or of the `rustyrepo` service user.
- An admin who abuses the API (see [Admin capabilities](#admin-capabilities)).
- Denial of service by authenticated users, and volumetric denial of
  service.
- Side channels.

Rustyrepo has not yet had an external security review. One is planned before
release 1.0.

## Listeners

The daemon has two listeners with different exposure:

| Listener | Default | Serves | Authentication |
|---|---|---|---|
| content (`content`) | `0.0.0.0:8080` | `GET`/`HEAD` of files below `<data_dir>/public` | none, or per publication (networks, basic auth) |
| admin (`admin`) | `127.0.0.1:8081` | web UI, REST API, `/metrics`, `/healthz`, `/readyz` | required for the API ([auth.md](auth.md)) |

- **Keep the admin listener on loopback** until TLS and logins are set up.
  To reach it remotely, use an SSH tunnel or a TLS reverse proxy (set
  `trusted_proxies`), or give it its own address with TLS, ideally on a
  management network. The container image listens on `0.0.0.0:8081` inside
  the container. Publish it only on the host's loopback (`-p
  127.0.0.1:8081:8081`) unless you need it elsewhere.
- **The admin listener serves some paths without login:** `/healthz`,
  `/readyz`, `/metrics` and the static UI files. `/metrics` reveals the
  version, repository names, job counts and sync times. If the admin
  listener is reachable beyond loopback, limit these paths at a proxy or
  firewall if that information matters.
- **Every admin response carries security headers:** a strict
  Content-Security-Policy (`default-src 'none'`, scripts and styles only from
  the server, `frame-ancestors 'none'`), `X-Content-Type-Options: nosniff`,
  `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer` and
  `Cross-Origin-Opener-Policy: same-origin`.
- **The content listener serves only publications.** It answers `GET` and
  `HEAD` and returns 405 for anything else. It decodes the path and refuses
  `.` and `..` segments, names starting with `.`, NUL bytes and backslashes.
  Every file is resolved (publications are symbolic links into immutable
  trees), and the result must lie below `public/` or `trees/`: a link to the
  database, the pool, the staging directories or the master key is answered
  with 404. Directory listings are optional (`directory_listing`). Hidden
  files are never listed.
- **Publication access rules** (`access` with `allow` and `users`) check the TCP
  peer address and HTTP basic auth. The content listener does not trust
  `X-Forwarded-For`. Behind a proxy, enforce network rules at the proxy
  ([auth.md](auth.md#basic-auth-on-the-content-listener)).

## TLS

Both listeners can terminate TLS themselves:

```yaml
# /etc/rustyrepo/conf.d/30-tls.yaml
content:
  listen: 0.0.0.0:443
  tls:
    cert: /etc/rustyrepo/tls/repo.example.com.pem
    key: /etc/rustyrepo/tls/repo.example.com.key

admin:
  listen: 192.0.2.10:8443
  tls:
    cert: /etc/rustyrepo/tls/admin.example.com.pem
    key: /etc/rustyrepo/tls/admin.example.com.key
```

- `cert` is a PEM file with the certificate followed by the intermediate
  certificates. `key` is the private key in PEM. Both must be readable by
  the `rustyrepo` user, for example `0640 root:rustyrepo` below
  `/etc/rustyrepo`.
- TLS 1.3 and 1.2 are offered, with ALPN `h2` and `http/1.1`. Client
  certificates are not supported on the listeners.
- Certificates are read at startup. Restart the service after you renew
  them (`systemctl restart rustyrepo`); a reload does not read them again,
  and `listen` and `tls` changes need a restart as well.
- Ports below 1024 need `CAP_NET_BIND_SERVICE` (see the comment in the
  systemd unit), or a proxy in front.
- With TLS on the admin listener, the default `secure_cookies: true` works.
  Do not switch it off as a workaround on a host that others can reach.
  Enable TLS instead.

**Outgoing TLS**

- Connections to upstreams, the identity provider and LDAP verify
  certificates against the system trust store.
- `ca_cert` of a remote (`tls.ca_cert`) and `ca_file` of
  `auth.oidc` **add** CA certificates to the system store.
- `ca_file` of `auth.ldap` **replaces** the system store for the directory.
- The CLI (`--server`) uses the system trust store. Add a private CA there.

**The CLI and plain HTTP.** If `--server` is an `http://` URL to a host other
than loopback, the CLI warns that tokens and passwords cross the network
unencrypted. Use `https://`.

## The master key and secrets at rest

`master_key` (default `/etc/rustyrepo/master.key`) holds a random 256-bit
key, base64-encoded. `rustyrepo init` creates it with mode 0600. The packages
then set it to `0640 root:rustyrepo`.

The master key seals these secrets in the database (ChaCha20-Poly1305 with a
random nonce, stored as `rrs1:…`):

- `password` and `token` values of remote `auth`, given inline in the
  configuration, in `apply` files, the API or the UI. They are sealed when
  they are stored. In configuration files prefer `password_file` and
  `token_file`, so that the files in `conf.d` hold no secrets.
- Private keys of local signing keys, generated or imported (`rustyrepo key
  generate`, `rustyrepo key import`, `signing_keys` in the configuration, the
  API and the UI).

The API, the UI and `rustyrepo export` show sealed values as `<redacted>`.
Sending `<redacted>` back keeps the stored value. Basic-auth passwords in
upstream URLs are masked in logs.

Some secrets are **not** sealed. They are files that rustyrepo reads at the
time of use. Protect them with file permissions (`0640 root:rustyrepo` or
`0600 rustyrepo`):

- `password_file` and `token_file` of a remote;
- `tls.client_key` of a remote;
- `ssh_key` of a remote;
- `bind_password_file` of `auth.ldap`;
- `client_secret_file` of `auth.oidc`;
- `secret_key_file` and `passphrase_file` of a declared signing key
  (see [Signing keys](#signing-keys));
- the TLS keys of the listeners.

Keep these files below `/etc/rustyrepo`. The systemd unit hides `/home` and
`/root` from the daemon, and local CLI commands started as root run as the
`rustyrepo` user, so a file only root can read is not usable.

Operational notes:

- **Back up the master key separately from the database.** A stolen backup
  of the database alone does not reveal sealed secrets. Without the master
  key, sealed secrets cannot be recovered. That includes the private parts
  of local signing keys, whose public keys your clients trust.
- There is no command to rotate the master key.
- The container image keeps the master key in the data volume
  (`/var/lib/rustyrepo/secrets/master.key`). A copy of the volume therefore
  contains both. Mount the key from a separate secret if your platform
  allows it, and set `master_key` to that path.
- The rsync daemon password is passed to `rsync` in the `RSYNC_PASSWORD`
  environment variable. It is not visible to other users
  (`ProtectProc=invisible` in the unit).
- API tokens and session IDs are stored as SHA-256 hashes. Passwords of
  `root` and of content users are stored as argon2id hashes.

## Signing keys

Repositories with `strategy: prune` or `rebuild`, or `resign: true`,
are signed with the key named in `signing_key`. Each signed tree includes the
public key: `repodata/repomd.xml.key` (RPM) and `archive-key.asc` (APT).

**Local keys.** The private key is sealed with the master key and only
decrypted to sign.

```sh
rustyrepo key generate repo-2027 --uid "Example Repo Signing <repo@example.com>"   # rsa4096 (default) or --algo ed25519
rustyrepo key import repo-2027 secret-key.asc      # an existing key, armored or binary; `-` reads stdin
rustyrepo key export repo-2027 > repo-2027.asc     # public key for clients
rustyrepo key list
```

Admins can also generate keys through the API and the UI (`POST
/api/v1/keys`). There the default algorithm is `ed25519`. Choose `rsa4096`
explicitly for the widest client support. Private keys can never be exported,
neither through the API nor with the CLI.

**Importing existing keys.** A key that clients already trust can be
imported with `rustyrepo key import NAME FILE [--passphrase-file F]`, by
admins through the API (`POST /api/v1/keys/import`) and the UI, or declared
under `signing_keys` in the configuration (see the
[admin guide](admin-guide.md#importing-an-existing-key)).

- **Passphrases.** A key protected by a passphrase is unlocked once, at the
  import. The passphrase is not stored and not logged. The stored copy has
  no passphrase of its own; like a generated key it is sealed with the
  master key. From then on the master key protects it, not the passphrase.
- **Key and passphrase files.** For `rustyrepo key import`, delete the
  exported file after the import (`shred -u`). For a declared key
  (`signing_keys.<name>.secret_key_file`, `passphrase_file`), the files must
  stay in place, because the fingerprint is compared at every start and
  reload. Keep them below `/etc/rustyrepo` with mode `0640 root:rustyrepo`
  (the unit hides `/home` and `/root`), and treat them like the master key:
  a key file next to its passphrase file is the private key. If that is not
  acceptable, import the key once with the CLI and do not declare it.
- **No silent replacement.** If a declared key file has another fingerprint
  than the stored key of that name, applying the configuration fails.
- **Through the API** the secret key travels in the request body: use it
  only over TLS. The import is written to the audit log (`key.import`, with
  the fingerprint).
- The copy that stays in your old keyring (`~/.gnupg`) or on the old server
  remains valid. Remove it when the migration is done.

**External signing (smartcard, HSM, gpg-agent).** Rustyrepo stores only the
public key and a command. To sign, it runs the command with `--detach-sign`
or `--clearsign` appended. The data goes to the command's stdin, and the
armored signature is read from its stdout.

```sh
rustyrepo key add-external repo-hsm --public-key repo-hsm.asc \
  --command "gpg --homedir /var/lib/rustyrepo/gnupg --batch --local-user 0x0123456789ABCDEF --armor"
```

- The command is split on whitespace and run directly, without a shell.
  Quoting and shell syntax do not work, so wrap complex setups in a script.
- `add-external` signs a probe and checks it against the public key before
  it stores the key.
- External keys can only be added on the server, with the CLI or under
  `signing_keys` in the configuration, never through the API.
- The daemon runs the command as the `rustyrepo` user, inside the systemd
  sandbox:
  - `ProtectHome=yes` hides `/home` and `/root`, so keep the GnuPG home below
    `/var/lib/rustyrepo` and pass `--homedir` (or set `GNUPGHOME` in a
    drop-in).
  - `PrivateDevices=yes` hides USB devices. A smartcard or USB HSM therefore
    needs a sandbox override, or access through a daemon such as `pcscd`.
  - Test the command as the service user before you rely on it.
- With gpg-agent, the private key stays in the agent or the token. Rustyrepo
  never sees it, and neither the master key nor the database holds it.

**Key rotation.** A repository has exactly one `signing_key`. Rustyrepo does
not sign with two keys at once, so a rotation is a client update followed by
a switch:

1. Create the new key: `rustyrepo key generate repo-2027 --uid "…"`.
2. Give clients the new public key **in addition to** the old one (`rustyrepo
   key export repo-2027`). With dnf, list both keys in `gpgkey`. With apt,
   put both keys in the keyring that `Signed-By` points to. See
   [vendor repositories](vendor-repositories.md).
3. Set `signing_key: repo-2027` in the repository's definition and apply it
   (`rustyrepo reload` for a repository declared in `conf.d`).
4. Run `rustyrepo sync <repo>`. The key fingerprint is part of the
   repository's change check, so the sync builds a new snapshot signed with
   the new key even if upstream did not change. Publications that follow
   `latest` switch at once. Pinned publications switch when you promote the
   new snapshot.
5. Remove the old key from clients. Delete it with `rustyrepo key delete
   repo-2026` once no repository refers to it.

Older snapshots keep their old signatures. Promoting one of them after step 5
publishes metadata that clients no longer trust.

If a key is compromised, switch immediately (steps 1, 3 and 4) and accept
that clients fail until they have the new key.

## Upstream verification

Every file referenced by upstream metadata is checked against the size and
checksum in that metadata before it enters the pool. The metadata itself is
only as trustworthy as its signature check:

- **Set `gpg_keys` on every remote that publishes signed metadata.** With
  `gpg_keys`, a sync requires a valid signature over `repomd.xml` (RPM) or
  `InRelease`/`Release` (APT) from one of those keys. A missing or bad
  signature fails the sync, and nothing is published. Without `gpg_keys`, no
  signature is checked, and integrity rests on TLS and the upstream server
  alone.
- `rustyrepo remote test <name>` (or the UI's connection test) fetches the
  top-level metadata and shows whether the signature verifies.
- `upload_gpg_keys` requires uploaded RPMs to be signed by one of the listed
  keys. It is not supported for APT repositories, because `.deb` files carry
  no standard signature.
- `ssh://` remotes without `ssh_known_hosts` accept the host key on first
  use (`StrictHostKeyChecking=accept-new`) and pin it in the staging
  directory. Give a `known_hosts` file to avoid trusting the first
  connection.
- With `strategy: mirror` and no `resign`, clients verify the upstream's
  own signature. With `prune`, `rebuild` or `resign`, clients trust your key,
  and rustyrepo's verification of upstream (`gpg_keys`) is what links the
  two.

See [vendor repositories](vendor-repositories.md) for examples.

## Hostile upstreams

A compromised mirror or upstream must not be able to:

- write outside the repository tree;
- exhaust disk or memory;
- make rustyrepo publish files that are not on this machine's own list of
  expected files.

These protections were added in phase 7 of the implementation plan.

- **Path traversal.** Every path taken from upstream metadata (`location
  href`, `Filename:`) or from rsync passes through `RelPath` (see
  `crates/rr-core/src/relpath.rs`). It refuses absolute paths, `..`
  components, empty paths and NUL bytes. `xml:base` locations (files on
  other servers) are refused.
- **Oversized files.** A download stops at the size announced in the
  metadata. Files without an announced size stop at 64 GiB if a checksum is
  known (installer images) and at 64 MiB if not (top-level metadata such as
  `repomd.xml` or `InRelease`). Mirror lists and metalinks stop at 1 MiB. A
  file larger than announced counts as a verification failure.
- **Decompression bombs.** Decompressing upstream metadata stops at the
  uncompressed size the metadata declares (plus 1 MiB). Without a declared
  size, the limit is 200 times the compressed size, but at least 256 MiB.
- **rsync symlinks.** rsync runs with a fixed set of flags (`--copy-links`,
  `--files-from` with the expected files only, a timeout). After the
  transfer, every file must be a regular file whose real path lies inside
  the staging directory. Rustyrepo refuses symbolic links, also in parent
  directories, because rsync with `--copy-links` never creates them, so one
  found there was planted.
- **Parsers** for RPM headers, rpm-md XML, deb822, `.deb` archives, rsync
  output and JWTs are fuzzed (see [Fuzzing](#fuzzing)). The first fuzzing
  run found an RPM header whose declared count made the parser reserve 5 GB.
  Allocations now follow the data present, not declared counts.
- **Atomic publication.** A failed or refused sync publishes nothing. The
  previous snapshot stays live. The `max_inaccessible` safeguard stops a
  pruned repository from shrinking to nothing when vendor credentials expire.

The tests are in `crates/rr-sync/tests/hostile.rs` (endless metadata, a
package larger than announced, a decompression bomb in `primary.xml`) and in
the unit tests of `rr-fetch` (links in rsync staging).

## Limits and timeouts

| What | Limit |
|---|---|
| Password logins (root, LDAP) | per user name and per source address: lockout after `auth.max_failures` failures, doubling up to `auth.lockout`; in memory |
| Web sessions | idle: `auth.session_idle` (default `8h`); absolute: `auth.session_lifetime` (default `12h`); root: `auth.root.session_lifetime` if set |
| Personal tokens | at most `auth.max_token_lifetime` |
| TLS handshake on the listeners | 30 s |
| Upstream requests | connect 30 s; per-request `timeout` of the remote (default `5m`); `retries` (default 4) with backoff; `downloads` in parallel; optional `bandwidth_limit` |
| LDAP | `auth.ldap.timeout` (default `10s`) per connection and operation |
| OIDC provider | connect 10 s, request 20 s; metadata cached for 1 h |
| Root-login webhook | 10 s |
| Pending OIDC logins | 10 minutes |
| Upstream data | see [Hostile upstreams](#hostile-upstreams) |

There is no general request rate limit or connection limit on either
listener. Basic auth on the content listener is limited per source address
(lockout after 10 failures, doubling up to 15 minutes); a successful
verification is cached for 10 minutes, so argon2id does not run on every
request. Package uploads
(`operator`) have no size limit and are written to `<data_dir>/tmp`. If a
listener is exposed to untrusted networks, put a reverse proxy with rate and
connection limits in front.

## Admin capabilities

The admin role is powerful by design. Grant it accordingly:

- Admins define remotes with `apply`, including file paths (`password_file`,
  `token_file`, `ssh_key`, `tls.client_key`, `gpg_keys`) and `file://` URLs.
  The daemon reads these paths as the `rustyrepo` user. An admin can
  therefore have any file readable by that user sent to an upstream server
  of their choice, for example as a basic-auth password. The master key
  itself is refused as a credential file, but other files are not.
- Admins choose `signing_key` per repository and can therefore get arbitrary
  upstream content signed with your key.
- Admins manage service tokens, content users and sessions, and read the
  audit log.

External signing commands and the root password can only be set on the host,
never through the API. The same holds for the daemon settings and for
declared signing keys: the configuration directory is writable by root only,
and the API does not accept `signing_keys` (their files are paths on the
server). Admins can import a secret key they hold through the API.

**Session lifetime of `root`.** By default root sessions follow the general
settings (8 hours idle, 12 hours absolute). For production, give the
break-glass account short sessions:

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  root:
    session_lifetime: 15m
```

Consider a shorter `auth.session_idle` as well if admins work on shared or
unattended workstations; the default of 8 hours favours convenience.

## Audit and logs

- **Audit log (database).** It records:
  - logins and failed, denied and locked logins (`auth.*`), with the
    client address;
  - every root attempt (`root.login`, `root.login.failed`) and root password
    resets;
  - token, content-user and session changes;
  - API changes: `apply`, deletions, `publish`, `unpublish`, job
    cancellation, `remote.recheck`, `key.generate`, `key.import`,
    `key.delete`.

  Each entry names the actor (`ldap:alice`, `token:ci`, `cli`, …). Entries
  for API changes have the source `api`, not the client address. To find the
  address, look up the actor's login. Syncs, uploads, gc and verify are not
  audit entries. They are jobs, and each job records who requested it
  (`rustyrepo job list`). Admins read the audit log with `GET
  /api/v1/audit` (filters: `action` as a prefix, `actor`, `limit`) or in the
  UI.
- **Application log.** The daemon writes it to standard output and
  therefore to the journal, or to `log.file`
  (`/var/log/rustyrepo/rustyrepo.log`, directory mode 0750 `rustyrepo`). The
  default format is JSON, one object per line (`log.format: json` or
  `text`), which log shippers can parse without patterns. Root login
  attempts, root password resets and revocations of users without a role
  are logged at WARN level. Forward the log to your SIEM and alert on
  `break-glass root login attempt`, or use `auth.root.webhook`. Reloads are
  logged too (`configuration reloaded`, `configuration reload failed`).
- **Job logs** go to `<data_dir>/logs/jobs/` and are kept for
  `log.job_log_retention_days` (default 90). Viewers can read them through
  the API.

## Running unprivileged

The packages create a system user `rustyrepo` and these paths:

| Path | Owner and mode |
|---|---|
| `/var/lib/rustyrepo` | `rustyrepo:rustyrepo 0750` |
| `/etc/rustyrepo` | `root:rustyrepo 0750` |
| `/etc/rustyrepo/conf.d` | `root:rustyrepo 0750` |
| `conf.d/00-rustyrepo.yaml` | `root:rustyrepo 0640` |
| `/var/log/rustyrepo` (created by the unit) | `rustyrepo:rustyrepo 0750` |
| `master.key` | `root:rustyrepo 0640` |

The daemon cannot change its own configuration or master key.

The systemd unit (`packaging/systemd/rustyrepo.service`) runs the daemon as
`rustyrepo` with `UMask=0027` and a sandbox. `systemd-analyze security
rustyrepo` rates it 1.2 (OK). The sandbox:

- `ProtectSystem=strict` with `ReadWritePaths=/var/lib/rustyrepo`,
  `LogsDirectory=rustyrepo` (`/var/log/rustyrepo`) and
  `ReadOnlyPaths=/etc/rustyrepo`;
- `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `ProtectProc=invisible`,
  `ProcSubset=pid`;
- `NoNewPrivileges`, an empty `CapabilityBoundingSet`,
  `RestrictSUIDSGID`, `MemoryDenyWriteExecute`, `LockPersonality`;
- `RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX`, `RestrictNamespaces`;
- `SystemCallFilter=@system-service` without `@privileged` and `@resources`;
- protection of kernel tunables, modules, logs, cgroups, clock and hostname.

`rsync` and `ssh` run as child processes under the same restrictions.

- If `data_dir` is not `/var/lib/rustyrepo`, add a drop-in with
  `ReadWritePaths=` for it.
- To bind ports below 1024, uncomment the two capability lines in the unit
  rather than running as root.
- Local CLI commands started as root re-execute as the owner of the data
  directory (through `setpriv`), so they do not leave root-owned files
  behind. Set `RUSTYREPO_NO_SETPRIV=1` to skip this.
- The container image runs as uid 10001, not as root.

## Crypto stack

- **TLS** everywhere is rustls with the `aws-lc-rs` provider: both
  listeners, upstream HTTPS, LDAP, OIDC, the root-login webhook and the CLI.
  Key exchange offers the post-quantum hybrid `X25519MLKEM768` first, then
  classical groups. TLS 1.3 and 1.2 are enabled. There is no OpenSSL in the
  binary.
- **Signature checks** (JWT: RS256/384/512, PS256/384/512, ES256/384, EdDSA;
  `alg: none` and HMAC are refused), PKCE and SHA-256 hashing use
  `aws-lc-rs`.
- **Secrets at rest:** ChaCha20-Poly1305 (`chacha20poly1305` crate).
- **Passwords:** argon2id (`argon2` crate).
- **OpenPGP** signing and verification: the `pgp` crate (rPGP). Generated
  keys are RSA-4096 or Ed25519.
- **Random values** (tokens, session IDs, nonces, salts, keys) come from the
  operating system's random number generator.

## Fuzzing

`fuzz/` has cargo-fuzz targets for all parsers that read untrusted input:

| Target | Input |
|---|---|
| `rpm_metadata` | rpm-md XML (`repomd.xml`, `primary`, `filelists`, `other`, …) |
| `rpm_header` | RPM package headers |
| `deb_metadata` | `Release`, `InRelease`, `Packages` (deb822) |
| `deb_package` | `.deb` files (ar archive, compressed control tarball) |
| `text_formats` | version strings, cron expressions, rsync output |
| `jwt` | JWTs and JWK sets |

`fuzz/run.sh [seconds] [target…]` seeds the corpora from the test fixtures
and runs each target. It needs a nightly toolchain and `cargo-fuzz`. Crashes
are stored in `fuzz/artifacts/<target>/`. The nightly CI workflow runs every
target for five minutes.

## Dependencies and licences

- `cargo-deny` runs in CI with `deny.toml`. It enforces a licence allowlist
  of permissive licences (no GPL, LGPL or AGPL in the statically linked
  binary), denies yanked crates and unknown registries or git sources, and
  checks the RustSec advisory database.
- GPL programs are used only as external processes, never linked: `rsync`
  (and `ssh` for `ssh://`), and optionally `gpg` as an external signing
  command. The container image includes rsync and openssh-client.
- Release artefacts (binaries, `.deb`, `.rpm`, container image) are signed
  with Sigstore cosign and carry build provenance attestations. The image
  ships with an SBOM. `.github/workflows/release.yml` shows how to verify
  them.

## Reporting vulnerabilities

Report vulnerabilities privately through the project's GitHub security
advisories ("Report a vulnerability" on the repository's Security tab). Do
not open public issues for them. Include the version (`rustyrepo version`),
the affected configuration and steps to reproduce.
