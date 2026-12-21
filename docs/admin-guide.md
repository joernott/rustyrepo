# Rustyrepo administration guide

This guide is for administrators who install and run Rustyrepo on Linux. It
covers installation, configuration, daily operations, monitoring, backup and
troubleshooting. Related documents:

- [auth.md](auth.md): login, roles, LDAP, OIDC, tokens
- [vendor-repositories.md](vendor-repositories.md): vendor repositories with
  partial access (`prune`, `on_inaccessible`)
- [api.md](api.md): REST API
- [security.md](security.md): hardening, threat model, exposure of the listeners
- [migration.md](migration.md): moving from reposync, createrepo_c,
  debmirror/apt-mirror and rsync scripts

Contents:

1. [Concepts](#1-concepts)
2. [Installation](#2-installation)
3. [File layout and the systemd unit](#3-file-layout-and-the-systemd-unit)
4. [Initialisation](#4-initialisation)
5. [Bootstrap configuration (`rustyrepo.toml`)](#5-bootstrap-configuration-rustyrepotoml)
6. [Repository configuration (`rustyrepo apply`)](#6-repository-configuration-rustyrepo-apply)
7. [Day-to-day operations](#7-day-to-day-operations)
8. [Scheduler and maintenance](#8-scheduler-and-maintenance)
9. [Monitoring](#9-monitoring)
10. [Logging](#10-logging)
11. [Backup and restore](#11-backup-and-restore)
12. [Upgrades](#12-upgrades)
13. [Performance](#13-performance)
14. [Troubleshooting](#14-troubleshooting)

## 1. Concepts

| Term | Meaning |
|---|---|
| Remote | An upstream repository: URL, credentials, trusted keys, download settings. |
| Repository | What Rustyrepo builds from one or more remotes and/or uploads, with a strategy (`mirror`, `prune`, `rebuild`), filters and publications. |
| Pool | Content-addressed store (`<data_dir>/pool`, by SHA-256). Every file is stored once, whatever the number of repositories that use it. |
| Snapshot | An immutable state of a repository. Every sync that sees a change creates one. |
| Publication | A URL path on the content listener that points to a snapshot. It either follows the latest snapshot (`follow = "latest"`) or is pinned and moved explicitly (`rustyrepo publish`). Switches are atomic (symlink swap). |
| Signing key | An OpenPGP key that signs metadata Rustyrepo writes (`prune`, `rebuild`, `resign`). Stored in the database, sealed with the master key, or an external signing command. |
| Job | A sync, upload, removal, garbage collection or pool verification, with its own log. |

Two configuration layers exist:

- the **bootstrap configuration** `/etc/rustyrepo/rustyrepo.toml`: paths,
  listeners, logging, scheduler, authentication. Read at start; changes need a
  restart.
- the **repository configuration** (remotes, repositories, publications),
  stored in the database. Manage it with `rustyrepo apply -f repos.toml`, the
  CLI, the [REST API](api.md) or the web UI.

## 2. Installation

Each release provides, for x86_64 and aarch64:

| Artefact | Name |
|---|---|
| Static binary (musl) | `rustyrepo-<version>-x86_64-unknown-linux-musl`, `rustyrepo-<version>-aarch64-unknown-linux-musl` |
| Debian/Ubuntu package | `rustyrepo_<version>-1_amd64.deb`, `..._arm64.deb` (Debian 12/13, Ubuntu 22.04/24.04) |
| RPM package | `rustyrepo-<version>-1.x86_64.rpm`, `...aarch64.rpm` (EL 8 to 10) |
| Container image | `ghcr.io/joernott/rustyrepo:<version>` and `:<major>.<minor>` (linux/amd64, linux/arm64) |
| Checksums | `SHA256SUMS` |

The `.deb` and `.rpm` packages contain the same static binary, so they do not
depend on the distribution's libraries. `rsync` and the SSH client are
recommended dependencies; they are needed only for `rsync://` and `ssh://`
remotes.

### Verify the artefacts

Every artefact has a Sigstore bundle (`<file>.sigstore.json`) and a build
provenance attestation:

```sh
sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify rustyrepo_0.1.0-1_amd64.deb --repo joernott/rustyrepo
cosign verify ghcr.io/joernott/rustyrepo:0.1.0 \
    --certificate-identity-regexp 'https://github.com/joernott/rustyrepo/' \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

### Debian and Ubuntu

```sh
apt install ./rustyrepo_0.1.0-1_amd64.deb
rustyrepo root reset-password        # break-glass password, see auth.md
systemctl enable --now rustyrepo
```

### RHEL, AlmaLinux, Rocky Linux, Oracle Linux (EL 8 to 10)

```sh
dnf install ./rustyrepo-0.1.0-1.x86_64.rpm
rustyrepo root reset-password
systemctl enable --now rustyrepo
```

Both packages:

- create the system user and group `rustyrepo` (home `/var/lib/rustyrepo`,
  no login shell);
- install `/usr/bin/rustyrepo`, `/etc/rustyrepo/rustyrepo.toml` (a
  configuration file: kept on upgrade, mode 0640 `root:rustyrepo`) and
  `/usr/lib/systemd/system/rustyrepo.service`;
- on first installation run `rustyrepo init`, which creates
  `/var/lib/rustyrepo` (0750, `rustyrepo:rustyrepo`), the database and the
  master key `/etc/rustyrepo/master.key` (0640, `root:rustyrepo`);
- on upgrade restart a running daemon (`systemctl try-restart`);
- on removal stop and disable the service.

Purging the `.deb` (`apt purge rustyrepo`) deletes `/etc/rustyrepo`
**including the master key**, but keeps `/var/lib/rustyrepo`. Without the
master key the stored secrets and signing keys in the database cannot be
decrypted; back the key up before purging. Removing the `.rpm` leaves both
directories in place.

The packages do not start the daemon. Adjust `/etc/rustyrepo/rustyrepo.toml`
first (at least `data_dir` if the data should live elsewhere, see
[section 3](#3-file-layout-and-the-systemd-unit)).

### Static binary

For other distributions, or to run without packages:

```sh
install -m 0755 rustyrepo-0.1.0-x86_64-unknown-linux-musl /usr/bin/rustyrepo
groupadd -r rustyrepo
useradd -r -g rustyrepo -d /var/lib/rustyrepo -s /usr/sbin/nologin rustyrepo
install -d -o root -g rustyrepo -m 0750 /etc/rustyrepo
install -o root -g rustyrepo -m 0640 rustyrepo.toml /etc/rustyrepo/   # e.g. packaging/rustyrepo.toml
install -d -o rustyrepo -g rustyrepo -m 0750 /var/lib/rustyrepo
rustyrepo init
chown root:rustyrepo /etc/rustyrepo/master.key && chmod 0640 /etc/rustyrepo/master.key
chown -R rustyrepo:rustyrepo /var/lib/rustyrepo
install -m 0644 rustyrepo.service /usr/lib/systemd/system/          # packaging/systemd/rustyrepo.service
systemctl daemon-reload
rustyrepo root reset-password
systemctl enable --now rustyrepo
```

These are the steps the package scripts perform (`packaging/deb/postinst`,
`packaging/rpm/pre.sh`, `packaging/rpm/post.sh`).

### Container image

The image is based on `debian:trixie-slim` with `rsync`, `openssh-client`
and `tzdata`, and runs as UID/GID 10001. Everything persistent, including the
master key (`/var/lib/rustyrepo/secrets/master.key`), lives in the volume
`/var/lib/rustyrepo`.

```sh
docker run -d --name rustyrepo \
    -p 8080:8080 -p 127.0.0.1:8081:8081 \
    -v rustyrepo-data:/var/lib/rustyrepo \
    -e TZ=Europe/Berlin \
    ghcr.io/joernott/rustyrepo:1.0
docker exec -i rustyrepo rustyrepo root reset-password
docker exec rustyrepo rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
docker cp repos.toml rustyrepo:/var/lib/rustyrepo/repos.toml
docker exec rustyrepo rustyrepo apply -f /var/lib/rustyrepo/repos.toml
```

- On the first `serve` with an empty volume the entrypoint runs
  `rustyrepo init`.
- `RUSTYREPO_ROOT_PASSWORD_FILE=/run/secrets/...` sets the break-glass
  password from a file at every start.
- The image's configuration (`packaging/container/rustyrepo.toml`) logs JSON
  and lets the admin listener listen on `0.0.0.0:8081` inside the container;
  publish port 8081 to loopback or a trusted network only (see
  [security.md](security.md)). To use the break-glass account through the
  published port, add the container network's gateway to `[auth.root] allow`.
- To change the configuration, mount your own file at
  `/etc/rustyrepo/rustyrepo.toml`; keep `master_key` inside the volume.
- The image has a health check (`rustyrepo health`).
- The scheduler uses the container's time zone; set `TZ`.
- Files referenced by the repository configuration (`gpg_keys`,
  `password_file`, `ssh_key`, ...) must be visible inside the container:
  mount them read-only.

## 3. File layout and the systemd unit

| Path | Contents |
|---|---|
| `/usr/bin/rustyrepo` | The single binary (CLI and daemon). |
| `/etc/rustyrepo/rustyrepo.toml` | Bootstrap configuration. |
| `/etc/rustyrepo/master.key` | Master key (base64, 32 bytes). Encrypts upstream passwords, tokens and signing keys in the database. |
| `/var/lib/rustyrepo/` | `data_dir`, owned by `rustyrepo`. |
| `<data_dir>/rustyrepo.db` (+ `-wal`, `-shm`) | SQLite database (WAL mode) unless `database` is set. |
| `<data_dir>/pool/sha256/` | Content-addressed blobs (read-only files). |
| `<data_dir>/trees/` | Materialised publication trees (hardlinks into the pool). |
| `<data_dir>/public/` | Content root: one symlink per publication path, pointing into `trees/`. |
| `<data_dir>/staging/<remote>/` | rsync staging copy per `rsync://`/`ssh://` remote (hardlinked with the pool), pinned SSH host keys. |
| `<data_dir>/tmp/` | Downloads in progress. |
| `<data_dir>/logs/jobs/<id>.log` | Job logs. |
| `<data_dir>/.lock`, per-repository locks | Coordinate the CLI and the daemon. |
| `~/.config/rustyrepo/credentials.json` | Tokens stored by `rustyrepo login` (per user, on client machines). |

**All directories below `data_dir` must be on one file system.** Blobs are
hardlinked from `tmp/` and `staging/` into the pool and from the pool into
`trees/`; hardlinks do not cross file systems. The database may live
elsewhere (`database`), but keep it on a local file system, not NFS.

**`data_dir` on NFS.** The pool, trees and staging may live on an NFS share
(tested with NFS v3): hardlinks, renames and file locks work there. Keep the
database local and mount the share at boot, before the daemon starts:

```text
# /etc/fstab
nfs-server:/export/rustyrepo  /srv/rustyrepo  nfs  rw,nfsvers=3,hard,nosuid,nodev,noexec,_netdev  0  0
```
```toml
# /etc/rustyrepo/rustyrepo.toml
data_dir = "/srv/rustyrepo"
database = "/var/lib/rustyrepo/rustyrepo.db"
```

The exported directory must be owned by the `rustyrepo` user (same uid on the
server) and must not be squashed to `nobody`. Add the mount to the unit, see
below.

### The systemd unit

`rustyrepo.service` runs `/usr/bin/rustyrepo -c /etc/rustyrepo/rustyrepo.toml serve`
as `rustyrepo:rustyrepo` with `Type=notify` (ready once both listeners are
bound). On stop, running jobs get 60 seconds to finish, then they are
cancelled (`TimeoutStopSec=120`). `Restart=on-failure`, `UMask=0027`,
`LimitNOFILE=65536`.

The unit is sandboxed: `ProtectSystem=strict` with write access only to
`/var/lib/rustyrepo`, `/etc/rustyrepo` read-only, `ProtectHome=yes`,
`PrivateTmp=yes`, no capabilities, a system call filter and
`MemoryDenyWriteExecute=yes`. Consequences:

- If `data_dir` or `database` is not below `/var/lib/rustyrepo`, allow it
  with a drop-in:

  ```sh
  systemctl edit rustyrepo
  ```
  ```ini
  [Unit]
  RequiresMountsFor=/srv/rustyrepo

  [Service]
  ReadWritePaths=/srv/rustyrepo
  ```

  `RequiresMountsFor` starts the daemon only after the file system is
  mounted; without it the daemon would create an empty `data_dir` on the
  mount point.
- Files below `/home`, `/root` and `/run/user` are invisible to the daemon.
  Put upstream password files, client certificates, SSH keys and trusted GPG
  keys below `/etc/rustyrepo` (group `rustyrepo`, mode 0640) or in system
  locations such as `/etc/pki/rpm-gpg` or `/usr/share/keyrings`.
- To listen on ports below 1024 (e.g. 80/443 on the content listener), add
  in a drop-in:

  ```ini
  [Service]
  CapabilityBoundingSet=CAP_NET_BIND_SERVICE
  AmbientCapabilities=CAP_NET_BIND_SERVICE
  ```

  Alternatively keep 8080 and put a reverse proxy in front.

### Running CLI commands on the server

Local commands work directly on the database and data directory, also while
the daemon runs (file locks prevent conflicting work). Run them as root or as
`rustyrepo`: when started as root, commands that touch the data directory
re-execute themselves as the owner of `data_dir` (via `setpriv`), so files
never end up owned by root. `init`, `config`, `createrepo`, `health`, `auth`
and `version` do not switch.

From other machines, use the API with `--server` (or `RUSTYREPO_SERVER`) and
a token; see [auth.md](auth.md):

```sh
export RUSTYREPO_SERVER=https://rustyrepo.example.com
rustyrepo login -u alice
rustyrepo status
```

Global options of every command: `-c/--config` (env `RUSTYREPO_CONFIG`,
default `/etc/rustyrepo/rustyrepo.toml`), `--json` (machine-readable output),
`--server` (env `RUSTYREPO_SERVER`; the token comes from `RUSTYREPO_TOKEN` or
the stored login).

## 4. Initialisation

```sh
rustyrepo init
```

`init` creates the directories below `data_dir`, the master key (if the file
does not exist), the database (applying all schema migrations) and the pool.
On a terminal it asks for the break-glass `root` password (empty: set it
later with `rustyrepo root reset-password`). It is idempotent: an existing
master key and database are kept.

Then:

```sh
rustyrepo config check                     # validate, print effective settings
rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
rustyrepo apply -f repos.toml --dry-run
rustyrepo apply -f repos.toml
rustyrepo sync --all
systemctl enable --now rustyrepo
```

## 5. Bootstrap configuration (`rustyrepo.toml`)

Source of truth: `crates/rr-core/src/config.rs` and
`crates/rr-core/src/auth_config.rs`. Annotated example:
[packaging/rustyrepo.toml](../packaging/rustyrepo.toml).

- Unknown keys are errors (typos are not silently ignored).
- Durations are a number with one unit: `s`, `m`, `h`, `d` or `w` (`90s`,
  `15m`, `12h`, `7d`). Combinations such as `1h30m` are not accepted.
- Cron expressions have five fields (`minute hour day-of-month month
  day-of-week`) with `*`, numbers, ranges, steps, lists, month and weekday
  names, and `@hourly`, `@daily`/`@midnight`, `@weekly`, `@monthly`,
  `@yearly`/`@annually`. They are evaluated in the system time zone.
- `rustyrepo config check` validates the file and prints the effective
  settings including defaults.
- The daemon reads the file only at start: `systemctl restart rustyrepo`
  after changes.

### Top level

| Key | Default | Meaning |
|---|---|---|
| `data_dir` | `/var/lib/rustyrepo` | Root of all state: pool, trees, public, staging, tmp, job logs. One file system. |
| `database` | `<data_dir>/rustyrepo.db` | SQLite database file. |
| `master_key` | `/etc/rustyrepo/master.key` | Master key file; created by `rustyrepo init`. Back it up separately from the database. |

### `[log]`

| Key | Default | Meaning |
|---|---|---|
| `format` | `"text"` | `"text"` or `"json"`. Output goes to stderr (the journal under systemd). |
| `level` | `"info"` | Filter directive, e.g. `"debug"` or `"rustyrepo=debug,info"`. The environment variable `RUSTYREPO_LOG` overrides it. |
| `job_log_retention_days` | `90` | Jobs older than this and their log files are deleted by garbage collection. `0` keeps them forever. |

### `[content]` and `[admin]`

Both sections have the same keys. The content listener serves the
publications; the admin listener serves the web UI (`/ui/`), the REST API
(`/api/v1`), `/metrics`, `/healthz` and `/readyz`.

| Key | Default | Meaning |
|---|---|---|
| `listen` | content: `"0.0.0.0:8080"`, admin: `"127.0.0.1:8081"` | Address and port. For IPv6 use `"[::]:8080"`. |
| `tls` | none | `{ cert = "...pem", key = "...pem" }` enables HTTPS (HTTP/2 and HTTP/1.1). Certificates are read at start. |
| `directory_listing` | `false` | HTML listings of directories on the content listener (the packaged configuration turns them on). Has no effect on the admin listener. |

Note: the `listen` defaults apply when the section is missing. If you write a
`[content]` or `[admin]` section, `listen` is required in it.

Keep the admin listener on loopback, or on a trusted network with TLS; see
[security.md](security.md).

### `[sync]`

| Key | Default | Meaning |
|---|---|---|
| `max_parallel_jobs` | `2` | Jobs that run at the same time (at most one per repository; `gc` and `verify` run alone). |
| `downloads_per_sync` | `8` | Concurrent downloads per sync, unless the remote sets `downloads`. |
| `rsync_binary` | `"rsync"` | rsync executable for `rsync://` and `ssh://` remotes. |
| `user_agent` | `"rustyrepo/<version>"` | HTTP `User-Agent` header. |

### `[scheduler]`

| Key | Default | Meaning |
|---|---|---|
| `missed_runs` | `"run-once"` | When the daemon was down at a scheduled time: `"run-once"` runs once after the start, `"skip"` waits for the next time. |
| `jitter` | `"0s"` | Delays each repository's scheduled sync by a stable offset between 0 and this value, to spread load on upstreams. Not applied to maintenance and verification. The shipped example sets `"5m"`. |
| `maintenance` | `"30 3 * * *"` | Cron expression for garbage collection and job log retention. `""` disables it. |
| `verify` | `"0 4 * * 0"` | Cron expression for pool verification (re-hashes every blob). `""` disables it. |

### `[auth]`, `[auth.root]`, `[auth.ldap]`, `[auth.oidc]`

Meaning and examples are in [auth.md](auth.md). Keys and defaults:

| Key | Default | Meaning |
|---|---|---|
| `auth.public_url` | none | Admin listener URL as browsers see it; required for OIDC. |
| `auth.session_lifetime` | `"12h"` | Absolute lifetime of a web session. |
| `auth.session_idle` | `"1h"` | Session ends after this long without requests. |
| `auth.secure_cookies` | `true` | `Secure` flag on session cookies. Set `false` only for plain HTTP on hosts other than localhost. |
| `auth.max_token_lifetime` | `"90d"` | Longest lifetime of a personal API token. |
| `auth.max_failures` | `5` | Failed password logins per user and per address before a lockout. |
| `auth.lockout` | `"15m"` | Longest lockout; it doubles with each further failure. |
| `auth.trusted_proxies` | `[]` | CIDRs of reverse proxies whose `X-Forwarded-For` is trusted. |
| `auth.root.allow` | `["127.0.0.0/8", "::1/128"]` | Networks the break-glass account may log in from. |
| `auth.root.session_lifetime` | `"15m"` | Session lifetime of `root`. |
| `auth.root.webhook` | none | URL that receives a JSON POST on every `root` login attempt. |
| `auth.ldap.kind` | required | `"active-directory"` (also Samba AD) or `"openldap"`. |
| `auth.ldap.urls` | required | `ldaps://` or `ldap://` URLs, several for failover. |
| `auth.ldap.starttls` | `false` | StartTLS on `ldap://` URLs. |
| `auth.ldap.allow_plaintext` | `false` | Allow `ldap://` without StartTLS to non-loopback hosts. |
| `auth.ldap.ca_file` | system store | CA certificates (PEM) of the directory. |
| `auth.ldap.bind_dn`, `auth.ldap.bind_password_file` | anonymous | Service account for searches (both or neither). |
| `auth.ldap.user_base` | required | Search base for users. |
| `auth.ldap.user_filter` | by `kind` | Must contain `{username}`. |
| `auth.ldap.group_lookup` | AD: `"nested"`, OpenLDAP: `"member-of"` | `"member-of"`, `"search"` or `"nested"` (AD only). |
| `auth.ldap.group_base` | `user_base` | Base for group searches. |
| `auth.ldap.group_filter` | `(\|(member={dn})(uniqueMember={dn})(memberUid={username}))` | Filter for `group_lookup = "search"`. |
| `auth.ldap.roles` | required | `{ admin = [...], operator = [...], viewer = [...] }`: groups per role. |
| `auth.ldap.timeout` | `"10s"` | LDAP operation timeout. |
| `auth.ldap.cache` | `"5m"` | How long a personal token's directory check is cached. |
| `auth.oidc.issuer` | required | Issuer URL. |
| `auth.oidc.client_id` | required | Client id. |
| `auth.oidc.client_secret_file` | none | For confidential clients. |
| `auth.oidc.scopes` | `["openid", "profile", "email"]` | Requested scopes. |
| `auth.oidc.username_claim` | `"preferred_username"` | Claim with the user name. |
| `auth.oidc.roles_claim` | `"groups"` | Claim with groups or roles; dotted paths allowed (`realm_access.roles`). |
| `auth.oidc.roles` | required | Claim values per role. |
| `auth.oidc.display_name` | `"Single sign-on"` | Label of the login button. |
| `auth.oidc.ca_file` | system store | CA certificates of the identity provider. |

### Environment variables

| Variable | Meaning |
|---|---|
| `RUSTYREPO_CONFIG` | Path of the bootstrap configuration (same as `-c`). |
| `RUSTYREPO_LOG` | Overrides `[log] level`. |
| `RUSTYREPO_SERVER` | Daemon URL for remote commands (same as `--server`). |
| `RUSTYREPO_TOKEN` | API token for remote commands. |
| `RUSTYREPO_ROOT_PASSWORD_FILE` | Container image only: break-glass password file applied at start. |
| `MIMALLOC_PURGE_DELAY` | Allocator tuning of the static build, see [Performance](#13-performance). |

## 6. Repository configuration (`rustyrepo apply`)

Remotes and repositories are described in a TOML file with `[[remote]]` and
`[[repository]]` tables and applied with:

```sh
rustyrepo apply -f repos.toml --dry-run   # show create/update/unchanged
rustyrepo apply -f repos.toml
rustyrepo export > current.toml           # current state as TOML, secrets redacted
```

Source of truth: `crates/rr-core/src/model.rs`.

Behaviour of `apply`:

- Remotes and repositories in the file are created or updated; ones not in
  the file are **not** deleted. Delete them with `rustyrepo repo delete` and
  `rustyrepo remote delete`.
- A repository's publications are replaced by the list in the file:
  publications that are no longer listed are unpublished.
- Signing keys named in `signing_key` must exist before `apply`
  (`rustyrepo key generate`).
- Publication paths must not overlap (one may not contain another), also
  across repositories.
- Inline secrets (`password`, `token`) are encrypted with the master key
  before they are stored. `export` prints them as `<redacted>`; applying a
  file with `<redacted>` keeps the stored value.
- Names of remotes and repositories: letters, digits, `-`, `_`, `.`; at most
  100 characters; not starting with `.`.
- Changes take effect for the next job; the daemon picks up schedule and
  access changes within a minute.

### `[[remote]]`

| Key | Default | Meaning |
|---|---|---|
| `name` | required | Name, referenced by repositories. |
| `type` | required | `"rpm"` or `"deb"`. |
| `url` | required | Base URL: `https://`, `http://`, `file://`, `rsync://` or `ssh://user@host/path`. For RPM the directory that contains `repodata/`; for APT the archive root that contains `dists/`. |
| `mirrors` | `[]` | Further base URLs with the same content, tried on failure. |
| `mirrorlist` | none | URL of a mirrorlist (one base URL per line). |
| `metalink` | none | URL of a metalink document. |
| `auth` | none | `{ type = "basic", username = "...", password = "..." }` or `password_file = "..."` (exactly one); `{ type = "bearer", token = "..." }` or `token_file = "..."`. Basic auth also works for rsync daemons. |
| `tls` | none | `{ client_cert = "...", client_key = "...", ca_cert = "..." }`: client certificate and key (PEM) and additional trusted CAs. |
| `proxy` | none | HTTP(S) proxy URL. |
| `gpg_keys` | `[]` | Trusted keys for the metadata signature (`repomd.xml.asc`, `InRelease`/`Release.gpg`). If set, a valid signature is required. |
| `downloads` | `[sync] downloads_per_sync` | Parallel downloads for this remote. |
| `bandwidth_limit` | none | Bytes per second: `500K`, `20M`, `1G` or a number. |
| `timeout` | `"5m"` | Per-request read timeout. |
| `retries` | `4` | Retries for transient errors (exponential backoff, up to 60 s). |
| `ssh_key` | none | SSH private key for `ssh://` remotes (readable only by `rustyrepo`). |
| `ssh_known_hosts` | pin on first use | `known_hosts` file for `ssh://` remotes. Without it, new host keys are accepted and pinned in the staging directory. |
| `treeinfo` | `false` | RPM: also mirror installer images listed in `.treeinfo`. |
| `on_inaccessible` | `"fail"` | Packages upstream refuses (401/403/404/410): `"fail"` fails the sync, `"skip"` leaves them out (strategies `prune` and `rebuild`). See [vendor-repositories.md](vendor-repositories.md). |
| `recheck_inaccessible` | `"7d"` | How long skipped packages are not requested again. |
| `max_inaccessible` | none | Safeguard: maximum skipped packages, a count (`25`) or a percentage (`"60%"`). |
| `suites` | required for APT | APT suites, e.g. `["trixie", "trixie-updates"]`. |
| `components` | all in `Release` | APT components. |
| `architectures` | all in `Release` | APT architectures (`all` is always included). |
| `sources` | `false` | APT: also mirror source packages. |

### `[[repository]]`

| Key | Default | Meaning |
|---|---|---|
| `name` | required | Repository name. |
| `type` | from the remotes | `"rpm"` or `"deb"`; required without remotes. All remotes must have the same type. |
| `remotes` | `[]` | Remote names. `mirror` and `prune` take exactly one; RPM `rebuild` takes several in priority order. |
| `sources` | `[]` | `["upload"]` accepts uploaded packages (strategy `rebuild`). |
| `strategy` | `"mirror"` | `mirror`, `prune` or `rebuild` (below). |
| `resign` | `false` | `mirror` only: replace the upstream metadata signature with ours. Needs `signing_key`. |
| `signing_key` | none | Signing key name. Required for `prune`, `resign`; used by `rebuild`. |
| `filters` | none | Package selection (below). `prune` and `rebuild` only. |
| `schedule` | none | Cron expression; the daemon syncs the repository at these times. |
| `retention` | `{ snapshots = 10 }` | Snapshots to keep. Older ones are deleted after a sync; published snapshots are always kept. |
| `publications` | `[]` | Publications (below). |
| `upload_gpg_keys` | `[]` | RPM uploads must be signed by one of these keys. Not supported for APT. |
| `apt` | see below | APT `rebuild`: properties of the generated repository. |

Strategies:

| Strategy | What it does | Constraints |
|---|---|---|
| `mirror` | Byte-identical copy of the upstream repository with its metadata and signature. With `resign = true` the metadata signature is replaced by ours. | One remote, no uploads, no filters. Any inaccessible package fails the sync. |
| `prune` | Keeps the packages that pass the filters and that upstream lets us download; rewrites the metadata for exactly that set and signs it with our key. RPM: primary, filelists, other, updateinfo and modules are pruned; sqlite databases, zchunk files and delta RPM metadata are dropped. APT: `Contents`, `dep11` and `cnf` indices are dropped. | One remote, no uploads, `signing_key` required. |
| `rebuild` | Generates the metadata from the package headers. RPM: from several remotes (a package is taken from the first remote that has it; updateinfo, comps and modules are merged) and/or uploads. APT: from uploads only. | APT `rebuild` cannot have remotes; use `prune` to filter an APT upstream. |

`filters`:

| Key | Meaning |
|---|---|
| `architectures` | Keep only these architectures; `noarch` and `all` are always kept. |
| `include` | Package name globs to include (default: all). |
| `exclude` | Package name globs to exclude. |
| `keep_newest` | Keep only the newest N versions of each name and architecture (rpm or dpkg version order). |
| `newer_than` | Drop packages built before this date (`YYYY-MM-DD`). |
| `older_than` | Drop packages built after this date (`YYYY-MM-DD`), e.g. to freeze a repository. |

`publications` entries:

| Key | Meaning |
|---|---|
| `path` | URL path below the content root, e.g. `rocky/9/BaseOS/x86_64/os`. Normalised (no leading or trailing `/`, no `..`, no component starting with `.`). |
| `follow` | `"latest"`: follows the newest snapshot after every sync. Omitted: pinned; it stays empty until a snapshot is promoted with `rustyrepo publish`. |
| `access` | `{ allow = ["10.0.0.0/8", "2001:db8::/32"], users = ["build"] }`: client networks and/or content users (HTTP basic auth, `rustyrepo content-user set`). If both are given, a client must pass both. |

`apt` (APT `rebuild`):

| Key | Default | Meaning |
|---|---|---|
| `suite` | `"stable"` | Suite and codename of the generated repository. |
| `component` | `"main"` | Component uploads go into. |
| `architectures` | `["amd64"]` | Architectures to publish; `all` packages appear in each. |
| `origin`, `label` | none | `Origin` and `Label` fields of the `Release` file. |

### Example

```toml
# Rocky Linux BaseOS, byte-identical, synced nightly.
[[remote]]
name = "rocky9-baseos"
type = "rpm"
url = "https://download.rockylinux.org/pub/rocky/9/BaseOS/x86_64/os/"
gpg_keys = ["/etc/pki/rpm-gpg/RPM-GPG-KEY-Rocky-9"]
bandwidth_limit = "50M"

[[repository]]
name = "rocky9-baseos"
remotes = ["rocky9-baseos"]
schedule = "0 2 * * *"
retention = { snapshots = 14 }
publications = [
  { path = "rocky/9/BaseOS/x86_64/os", follow = "latest" },
  { path = "rocky/9/BaseOS/x86_64/prod" },          # pinned, promoted after tests
]

# EPEL, only x86_64 and the newest two versions, re-signed.
[[remote]]
name = "epel9"
type = "rpm"
url = "https://dl.fedoraproject.org/pub/epel/9/Everything/x86_64/"

[[repository]]
name = "epel9"
remotes = ["epel9"]
strategy = "prune"
signing_key = "repo"
filters = { architectures = ["x86_64"], keep_newest = 2, exclude = ["*-debuginfo"] }
schedule = "30 2 * * *"
publications = [{ path = "epel/9/x86_64", follow = "latest" }]

# Debian trixie main, amd64, over rsync.
[[remote]]
name = "debian"
type = "deb"
url = "rsync://ftp.de.debian.org/debian/"
suites = ["trixie", "trixie-updates"]
components = ["main"]
architectures = ["amd64"]
gpg_keys = ["/usr/share/keyrings/debian-archive-keyring.gpg"]

[[repository]]
name = "debian"
remotes = ["debian"]
schedule = "0 4 * * *"
publications = [{ path = "debian", follow = "latest" }]

# Internal RPM packages, uploaded by CI, signed with our key.
[[repository]]
name = "internal-el9"
type = "rpm"
strategy = "rebuild"
sources = ["upload"]
signing_key = "repo"
publications = [{ path = "internal/el9", follow = "latest",
                  access = { allow = ["10.0.0.0/8"] } }]
```

### Signing keys

```sh
rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"   # --algo rsa4096 (default) or ed25519
rustyrepo key import legacy ./secret-key.asc        # ASCII-armored, without passphrase; `-` reads stdin
rustyrepo key add-external hsm --public-key ./pub.asc \
    --command "gpg --batch --local-user ABCD1234 --armor"
rustyrepo key list
rustyrepo key export repo > repo.asc                # public key
rustyrepo key delete legacy                         # only if no repository uses it
```

- Generated and imported keys are stored in the database, encrypted with the
  master key. `rsa4096` (the default) works with every client; check that
  your oldest clients support `ed25519` before you use it.
- An external key runs the given command with the data on stdin;
  `--detach-sign` or `--clearsign` is appended, and the command must write an
  ASCII-armored signature. Under systemd the command runs inside the
  sandbox (no `/home`, read-only `/etc`); keep its state, such as a
  `GNUPGHOME`, below `data_dir`.
- Every publication signed by Rustyrepo contains the public key:
  `repodata/repomd.xml.key` (RPM) or `archive-key.asc` (APT, in the
  publication root).

Client configuration for re-signed repositories, and how to handle the
vendor's package signatures, is described in
[vendor-repositories.md](vendor-repositories.md).

## 7. Day-to-day operations

### Sync

```sh
rustyrepo sync rocky9-baseos epel9    # in the foreground, one after the other
rustyrepo sync --all                  # every repository that has a remote
rustyrepo sync --force epel9          # build a new snapshot although upstream did not change
rustyrepo --server https://rr.example.com sync --no-wait epel9   # queue in the daemon, print the job id
rustyrepo remote test epel9           # fetch and verify upstream metadata, no snapshot
```

A sync fetches the upstream metadata, verifies the signature (if `gpg_keys`
is set), downloads only files not yet in the pool (verified against the
checksums in the metadata), builds the snapshot, applies retention and moves
the publications that follow `latest`. If upstream did not change since the
last snapshot, no snapshot is created. Nothing is published before a
snapshot is complete, so a failed or cancelled sync leaves the publications
unchanged.

Exit code: non-zero if any repository failed. A sync that succeeded with
warnings (for example skipped packages) ends in job state `warning`.

Partial-access upstreams:

```sh
rustyrepo remote skips vendor      # packages left out, and why
rustyrepo remote recheck vendor    # ask upstream again at the next sync
```

### Snapshots

```sh
rustyrepo snapshot list epel9
rustyrepo snapshot show 42 --files
rustyrepo snapshot diff 42               # against the previous snapshot
rustyrepo snapshot diff 42 --base 37
rustyrepo snapshot delete 37             # not possible while published; run gc afterwards
```

### Publish, promote, roll back, unpublish

```sh
rustyrepo publication list
rustyrepo publish rocky/9/BaseOS/x86_64/prod rocky/9/BaseOS/x86_64/os   # promote what the test path serves
rustyrepo publish rocky/9/BaseOS/x86_64/prod 41                         # roll back to snapshot 41
rustyrepo unpublish rocky/9/BaseOS/x86_64/prod
```

- The publication must exist (listed in the repository's `publications`)
  and the snapshot must belong to the same repository.
- The switch is atomic. Checksum-named RPM metadata and APT `by-hash/` files
  of the previous snapshot stay reachable, so clients in the middle of an
  update do not fail.
- Roll back pinned publications. A publication with `follow = "latest"`
  returns to the newest snapshot at the next sync, even if upstream did not
  change. To hold a following publication, remove `follow` in the
  configuration and apply it, or delete the bad snapshot after moving away
  from it.
- `unpublish` removes the publication; it comes back at the next `apply` if
  it is still in the file.
- Old trees are removed by garbage collection after one hour.

### Upload and remove packages

For repositories with `strategy = "rebuild"` and `sources = ["upload"]`:

```sh
rustyrepo upload internal-el9 ./build/*.rpm
rustyrepo upload --replace internal-el9 ./build/foo-1.0-1.el9.x86_64.rpm   # same file name, new content
rustyrepo repo uploads internal-el9
rustyrepo remove internal-el9 'foo-debuginfo*'      # path, NEVRA or name glob
```

Each upload or removal rebuilds the metadata and creates a snapshot right
away. Uploading an identical file is a no-op; a different file with the same
name needs `--replace`. With `--server`, the files are sent to the daemon.

### Garbage collection

```sh
rustyrepo gc --dry-run              # what would be removed
rustyrepo gc                        # unreferenced data older than 1h
rustyrepo gc --grace 0s             # everything unreferenced right now
```

`gc` removes publication trees no publication points to, blobs no snapshot
or upload references, temporary files older than a week, and jobs (with
their logs) older than `job_log_retention_days`. It needs exclusive access:
it fails while a sync or publish is running. The dry run takes no lock, so
its numbers can be slightly off during a sync. The daemon runs `gc` in the
maintenance window.

### Verify

```sh
rustyrepo verify
```

Re-hashes every blob in the pool and checks that every file a snapshot or
upload refers to exists. Lists corrupt and missing blobs and exits non-zero
if there are any. It reads all data; the daemon runs it weekly.

To repair, restore the listed blobs from backup into
`pool/sha256/<first two hex digits>/<sha256>`. Content of mirrored
repositories can also be downloaded again: remove a corrupt blob file from
the pool by hand (a sync reuses any file that is present), then run
`rustyrepo sync --force <repo>`. Uploaded packages exist only in the pool:
upload them again or restore them from backup.

### Disk usage

```sh
rustyrepo usage
```

Shows per repository the number of snapshots, files, size and the size only
this repository uses, plus the pool, referenced and unreferenced totals
(what `gc` would free) and the free space of the file system. It lists the
whole pool, so it takes a moment on large installations.

### Dependency closure

```sh
rustyrepo closure epel9 -l rocky9-baseos -l rocky9-appstream
rustyrepo closure vendor-el9 --newest --snapshot 42
```

Lists requirements of the repository's packages that nothing in it or in the
lookaside repositories satisfies, like `dnf repoclosure`. Exit code 1 if
there are any; useful as a gate before promoting.

### Jobs and logs

```sh
rustyrepo status                   # running and queued jobs
rustyrepo job list --repo epel9 --limit 50
rustyrepo job show 123
rustyrepo job log 123
rustyrepo --server https://rr.example.com job log --follow 123
rustyrepo job cancel 123           # queued jobs; with --server also running ones
```

Job states: `queued`, `running`, `succeeded`, `warning`, `failed`,
`cancelled`. A daemon restart marks jobs that were running as `failed`
("interrupted"); published snapshots are not affected.

### Remotes and repositories

```sh
rustyrepo remote list
rustyrepo remote show epel9
rustyrepo repo list
rustyrepo repo show epel9
rustyrepo repo delete epel9        # unpublishes its publications, then deletes it
rustyrepo remote delete epel9
```

Delete the repositories that use a remote before deleting the remote; the
CLI does not check this.

### Access to the content listener

```sh
printf '%s\n' "$PASSWORD" | rustyrepo content-user set build
rustyrepo content-user list
rustyrepo content-user delete build
```

Users and networks are attached to publications with `access` (see above).
Changes reach a running daemon within 30 seconds. Tokens, sessions and the
break-glass account are described in [auth.md](auth.md).

## 8. Scheduler and maintenance

The daemon's scheduler checks schedules at least once a minute:

- **Repository syncs**: every repository with `schedule`. If a sync of the
  repository is already queued, no second one is queued. `jitter` spreads
  start times.
- **Maintenance** (`[scheduler] maintenance`, default 03:30 daily): garbage
  collection with a grace period of one hour, job log retention.
- **Pool verification** (`[scheduler] verify`, default Sunday 04:00): as
  `rustyrepo verify`; a failed verification is a failed job and shows up on
  the dashboard.

Jobs run in queue order, at most `max_parallel_jobs` at once and one per
repository. `gc` and `verify` run alone. Snapshot retention is applied after
each sync, not in the maintenance window.

A repository seen for the first time starts counting from now: the first
scheduled sync happens at the next matching time. After downtime,
`missed_runs` decides whether missed runs are caught up once.

Without the daemon, run the same work from cron or a systemd timer:

```sh
rustyrepo sync --all && rustyrepo gc
```

## 9. Monitoring

Endpoints on the admin listener. They need no login; do not expose the
admin listener to untrusted networks ([security.md](security.md)).

| Endpoint | Meaning |
|---|---|
| `/healthz` | Process is up (always `200 ok`). |
| `/readyz` | Database is usable (`200 ready`, else `503`). |
| `/metrics` | Prometheus text format. |

`rustyrepo health` requests `/readyz` from the admin listener configured on
this host (loopback if it listens on all addresses; TLS certificates are not
checked) and exits 0 when ready. The container image uses it as health
check.

Metrics:

| Metric | Type | Labels | Meaning |
|---|---|---|---|
| `rustyrepo_info` | gauge | `version` | Build information. |
| `rustyrepo_uptime_seconds` | gauge | | Seconds since start. |
| `rustyrepo_jobs` | gauge | `state` | Jobs in the database by state (until purged by retention). |
| `rustyrepo_jobs_running` | gauge | | Jobs running in this daemon. |
| `rustyrepo_repository_last_success_timestamp_seconds` | gauge | `repository` | End of the last successful sync. |
| `rustyrepo_repository_snapshots` | gauge | `repository` | Number of snapshots. |
| `rustyrepo_repository_latest_snapshot_timestamp_seconds` | gauge | `repository` | Creation time of the newest snapshot. |
| `rustyrepo_content_requests_total` | counter | `code` (`2xx`...) | Requests on the content listener. |
| `rustyrepo_content_bytes_total` | counter | | Bytes served by the content listener. |
| `rustyrepo_api_requests_total` | counter | | Authenticated API requests. |

Example alerts:

```yaml
- alert: RustyrepoSyncStale
  expr: time() - rustyrepo_repository_last_success_timestamp_seconds > 2 * 86400
- alert: RustyrepoDown
  expr: up{job="rustyrepo"} == 0
- alert: RustyrepoContentErrors
  expr: rate(rustyrepo_content_requests_total{code="5xx"}[10m]) > 0
```

Monitor the free space of the file system holding `data_dir` with your usual
node metrics; `rustyrepo usage` shows what `gc` would free. Failed syncs and
failed verifications are listed on the web UI dashboard.

## 10. Logging

- The application log goes to stderr: the journal under systemd
  (`journalctl -u rustyrepo`), the container log in the image.
- `[log] format = "json"` produces one JSON object per line for log
  shippers.
- `[log] level` or `RUSTYREPO_LOG` set the filter, for example
  `RUSTYREPO_LOG=debug rustyrepo sync epel9` for one command, or a drop-in
  with `Environment=RUSTYREPO_LOG=debug` for the daemon.
- Each job also writes its own log to `<data_dir>/logs/jobs/<id>.log`
  (`rustyrepo job log`, live in the web UI). Garbage collection deletes job
  logs older than `job_log_retention_days`.
- Login attempts of `root` are logged at WARN level; actions are recorded in
  the audit log in the database ([auth.md](auth.md)).

## 11. Backup and restore

What to back up:

| Item | Why |
|---|---|
| Master key (`master_key`) | Without it, upstream passwords, tokens and signing keys in the database cannot be decrypted. Store it separately from the database backup. |
| Database (`database`) | Configuration, snapshots, publications, signing keys (encrypted), users, tokens, audit log. |
| `/etc/rustyrepo/` | Bootstrap configuration and files it or the repositories reference (password files, client certificates, SSH keys, LDAP/OIDC secrets). Also `gpg_keys` and `upload_gpg_keys` files kept elsewhere. |
| `<data_dir>/pool/` | Package and metadata files. Mirrored content can be downloaded again (slow, and upstream content may be gone); **uploaded packages exist only here**. |
| `repos.toml` | Keep it in version control; `rustyrepo export` gives the current state (secrets redacted). |

External signing keys (HSM, gpg-agent) are outside Rustyrepo; back them up
as the key owner requires.

The database uses WAL mode: do not copy the file alone while the daemon
runs. Either stop the daemon, or use SQLite's online backup:

```sh
sqlite3 /var/lib/rustyrepo/rustyrepo.db ".backup '/backup/rustyrepo.db'"
```

A consistent backup of everything:

```sh
systemctl stop rustyrepo
tar -C / -cpf /backup/rustyrepo.tar etc/rustyrepo var/lib/rustyrepo   # tar keeps hardlinks
systemctl start rustyrepo
```

For an online backup, back up the database first, then the pool: blobs added
afterwards are harmless, and garbage collection only removes blobs the
database no longer references. Avoid the maintenance window during the copy.
`trees/`, `public/`, `staging/`, `tmp/` and `logs/` can be left out; tools
that copy the whole `data_dir` must preserve hardlinks (`rsync -aH`, `tar`),
otherwise the copy is much larger than the original.

Restore:

1. Install the same Rustyrepo version as the backup (or newer).
2. Restore `/etc/rustyrepo` (including the master key), the database and
   `pool/` into a `data_dir` on **one** file system; owner `rustyrepo`.
3. `rustyrepo init` (creates missing directories, keeps key and database).
4. `rustyrepo verify` to check that every referenced blob is present.
5. Start the daemon. Publications that follow `latest` get their tree back
   at the next sync of their repository (`rustyrepo sync <repo>`, which also
   works for upload repositories). Pinned publications whose trees were not
   restored: run `rustyrepo publish <path> <snapshot>` with the ids from
   `rustyrepo publication list`.

## 12. Upgrades

1. Read the release notes (`CHANGELOG.md`).
2. Back up the database and the master key. Schema migrations run
   automatically when the new version opens the database; an older version
   cannot open a migrated database, so a downgrade means restoring the
   backup.
3. Upgrade:
   - `.deb`/`.rpm`: `apt install ./rustyrepo_<new>.deb` or
     `dnf install ./rustyrepo-<new>.rpm`. A running daemon is restarted;
     running syncs get 60 seconds, then they are cancelled and marked failed.
     Your `/etc/rustyrepo/rustyrepo.toml` is kept.
   - Static binary: replace `/usr/bin/rustyrepo`, then
     `systemctl restart rustyrepo`.
   - Container: pull the new tag and recreate the container with the same
     volume.
4. `rustyrepo config check` reports keys that are no longer valid.
5. Check `rustyrepo status`, `journalctl -u rustyrepo` and the dashboard.

To avoid cancelling long syncs, upgrade when no sync is running
(`rustyrepo status`).

## 13. Performance

- **createrepo**: `rustyrepo createrepo` is on par with `createrepo_c` in
  speed and writes semantically identical metadata. `--update` reuses
  unchanged packages from its cache (a no-op update of about 20,000
  packages took 1.6 s in development benchmarks). `--workers` sets the
  parallelism (default: number of CPUs).
- **Allocator**: the static musl build (also inside the `.deb`, `.rpm` and
  the container image) uses mimalloc, because musl's allocator is slow with
  many threads. mimalloc keeps freed memory longer, so peak memory is
  higher. `MIMALLOC_PURGE_DELAY=0` returns memory immediately and lowers the
  peak, at the cost of about 70 % more time. For the daemon:

  ```ini
  # systemctl edit rustyrepo
  [Service]
  Environment=MIMALLOC_PURGE_DELAY=0
  ```
- **Memory of large repositories**: upstream metadata is processed as a
  stream, so memory does not grow with the size of the upstream. The script
  `tests/perf/memory-budget.sh [MiB]` (default budget 384 MiB) prunes EPEL 9,
  AlmaLinux 9 AppStream, Debian trixie main and Ubuntu noble universe to one
  package each and reports duration and peak memory per sync; it needs
  network access and downloads about 600 MB of metadata. Run it against an
  installed binary with `RR=/usr/bin/rustyrepo tests/perf/memory-budget.sh`.
- **Concurrency**: total download concurrency is up to
  `max_parallel_jobs` x `downloads_per_sync` (or the remote's `downloads`).
  Lower `downloads` or set `bandwidth_limit` for upstreams with rate limits;
  use `jitter` so that many repositories with the same schedule do not start
  at once.
- **Prune** downloads only the best compression variant of each APT index
  and skips `Contents`, `dep11` and `cnf`, which reduces downloads
  considerably for filtered APT repositories.
- **Storage**: the pool deduplicates across repositories and snapshots;
  trees are hardlinks. The file system needs enough inodes for many small
  files. `verify` and `usage` read or list the whole pool; schedule `verify`
  off-peak.
- **rsync** remotes keep a staging copy (hardlinked with the pool), so rsync
  quick checks and delta transfers work across runs.

## 14. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `... rustyrepo.db does not exist; run rustyrepo init first` | Wrong `-c`/`RUSTYREPO_CONFIG`, or not initialised. Run `rustyrepo init` with the configuration the daemon uses. |
| `invalid configuration in ...` | Syntax error, unknown key or invalid value. `rustyrepo config check` shows the location. A `[content]`/`[admin]` section without `listen` is an error. |
| Daemon does not start: `content listener ...` / `admin listener ...` | Port in use or not permitted. Change `listen`; ports below 1024 need `CAP_NET_BIND_SERVICE` (section 3). |
| `cannot switch to the owner (uid ...)` | The CLI ran as root and could not run `setpriv`. Run the command as the data directory's owner: `sudo -u rustyrepo rustyrepo ...`. |
| `Permission denied` on files in `/home` or `/root` | The systemd sandbox hides them. Move the files below `/etc/rustyrepo` (group `rustyrepo`, 0640). |
| Writes to a custom `data_dir` fail under systemd | Add `ReadWritePaths=` in a drop-in (section 3). |
| `another sync or publish is running; try again later` | `gc` needs exclusive access. Retry later or let the maintenance window do it. |
| `a sync is already running` | The repository is locked by another sync (CLI or daemon). Wait, or check `rustyrepo status`. |
| Sync fails: `N packages are not accessible ...` | Upstream refuses packages (missing entitlement, 404). Use `strategy = "prune"` with `on_inaccessible = "skip"`; see [vendor-repositories.md](vendor-repositories.md). |
| Sync fails: too many inaccessible packages | `max_inaccessible` was exceeded, usually expired credentials. Check with `rustyrepo remote test`; after fixing, `rustyrepo remote recheck`. |
| Signature verification of the metadata fails | `gpg_keys` does not contain the upstream signing key, or the key rotated. Update the key file. |
| `signing key X does not exist` on `apply` | Create it first: `rustyrepo key generate X --uid ...`. |
| `publication A of B overlaps with ...` | Publication paths must not contain each other. Choose distinct paths. |
| Clients: `repomd.xml GPG signature verification error` | For `prune`, `rebuild` and `resign`, the metadata is signed with your key: clients need `repodata/repomd.xml.key` (APT: `archive-key.asc`) as `gpgkey`/`Signed-By`. |
| Clients get 404 on a pinned publication | Pinned publications are empty until promoted: `rustyrepo publish <path> <snapshot-or-path>`. |
| Clients get 401/403 | Publication `access` rules: client address not in `allow`, or missing basic auth user. Behind a proxy, set `[auth] trusted_proxies`. |
| Disk full | `rustyrepo usage`, lower `retention`, delete snapshots, `rustyrepo gc`. For rsync remotes, `staging/<remote>` holds hardlinks of the current upstream files: they share space with the pool, but a blob that is still in staging frees no space when `gc` removes it from the pool. |
| Jobs stay `queued` | `max_parallel_jobs` reached, or a `gc`/`verify` job is running (they run alone). `rustyrepo status`. |
| A job is `failed` with "interrupted (process stopped)" | The daemon was restarted during the job. Run the sync again. |
| Scheduled syncs run at the wrong hour | Cron times use the system time zone (`timedatectl`; `TZ` in containers). |
| `verify` reports corrupt or missing blobs | See [Verify](#verify); check the storage for hardware errors. |
| More detail needed | `RUSTYREPO_LOG=debug`, `rustyrepo job log <id>`. |
