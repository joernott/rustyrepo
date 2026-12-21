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
5. [Configuration (`/etc/rustyrepo/conf.d`)](#5-configuration-etcrustyrepoconfd)
6. [Remotes, repositories and signing keys](#6-remotes-repositories-and-signing-keys)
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
| Publication | A URL path on the content listener that points to a snapshot. It either follows the latest snapshot (`follow: latest`) or is pinned and moved explicitly (`rustyrepo publish`). Switches are atomic (symlink swap). |
| Signing key | An OpenPGP key that signs metadata Rustyrepo writes (`prune`, `rebuild`, `resign`). Stored in the database, sealed with the master key, or an external signing command. |
| Job | A sync, upload, removal, garbage collection or pool verification, with its own log. |

Two kinds of configuration exist:

- the **daemon settings**: paths, listeners, logging, scheduler,
  authentication. They live in YAML files in `/etc/rustyrepo/conf.d`
  ([section 5](#5-configuration-etcrustyrepoconfd)). Most of them take
  effect with `rustyrepo reload`; paths and listeners need a restart.
- the **repository configuration** (remotes, repositories, publications,
  signing keys), stored in the database. Declare it in the same YAML files
  ([section 6](#6-remotes-repositories-and-signing-keys)), or manage it with
  the CLI, the [REST API](api.md) or the web UI.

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
- install `/usr/bin/rustyrepo`, the configuration file
  `/etc/rustyrepo/conf.d/00-rustyrepo.yaml` (kept on upgrade, mode 0640
  `root:rustyrepo`), `/etc/logrotate.d/rustyrepo` and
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

The packages do not start the daemon. Add your settings in a file of your
own in `/etc/rustyrepo/conf.d` first, for example `50-site.yaml` (at least
`data_dir` if the data should live elsewhere, see
[section 3](#3-file-layout-and-the-systemd-unit)); do not edit the packaged
file ([section 5](#5-configuration-etcrustyrepoconfd)).

### Static binary

For other distributions, or to run without packages:

```sh
install -m 0755 rustyrepo-0.1.0-x86_64-unknown-linux-musl /usr/bin/rustyrepo
groupadd -r rustyrepo
useradd -r -g rustyrepo -d /var/lib/rustyrepo -s /usr/sbin/nologin rustyrepo
install -d -o root -g rustyrepo -m 0750 /etc/rustyrepo /etc/rustyrepo/conf.d
install -o root -g rustyrepo -m 0640 00-rustyrepo.yaml /etc/rustyrepo/conf.d/   # packaging/conf.d/00-rustyrepo.yaml
install -d -o rustyrepo -g rustyrepo -m 0750 /var/lib/rustyrepo
rustyrepo init
chown root:rustyrepo /etc/rustyrepo/master.key && chmod 0640 /etc/rustyrepo/master.key
chown -R rustyrepo:rustyrepo /var/lib/rustyrepo
install -m 0644 rustyrepo.service /usr/lib/systemd/system/          # packaging/systemd/rustyrepo.service
install -m 0644 rustyrepo /etc/logrotate.d/                         # packaging/logrotate/rustyrepo, for log.file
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
    -v /srv/rustyrepo/conf.d/50-site.yaml:/etc/rustyrepo/conf.d/50-site.yaml:ro \
    -e TZ=Europe/Berlin \
    ghcr.io/joernott/rustyrepo:0.1
docker exec -i rustyrepo rustyrepo root reset-password
docker exec rustyrepo rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
docker exec rustyrepo rustyrepo reload      # after a change of a mounted file
```

- On the first `serve` with an empty volume the entrypoint runs
  `rustyrepo init`.
- `RUSTYREPO_ROOT_PASSWORD_FILE=/run/secrets/...` sets the break-glass
  password from a file at every start.
- The image's configuration
  (`packaging/container/conf.d/00-rustyrepo.yaml`, installed as
  `/etc/rustyrepo/conf.d/00-rustyrepo.yaml`) logs JSON lines to standard
  output (`docker logs`) and lets the admin listener listen on
  `0.0.0.0:8081` inside the container; publish port 8081 to loopback or a
  trusted network only (see [security.md](security.md)). To use the
  break-glass account through the published port, add the container
  network's gateway to `auth.root.allow`.
- To change settings or to declare remotes, repositories and signing keys,
  mount further `*.yaml` files into `/etc/rustyrepo/conf.d` (as above); they
  are merged with the image's file in the order of the file names. Keep
  `master_key` inside the volume. Apply changes with
  `docker exec rustyrepo rustyrepo reload` or `docker kill -s HUP rustyrepo`
  ([section 5](#applying-changes-rustyrepo-reload)).
- The image has a health check (`rustyrepo health`).
- The scheduler uses the container's time zone; set `TZ`.
- Files referenced by the configuration (`gpg_keys`, `password_file`,
  `ssh_key`, `secret_key_file`, ...) must be visible inside the container:
  mount them read-only.
- Changes made in the web UI or through the API are written to
  `/etc/rustyrepo/conf.d/zz-rustyrepo-managed.yaml`
  ([section 6](#changes-made-in-the-web-ui-or-through-the-api)). In the
  image that file is a link to `/var/lib/rustyrepo/config/` in the volume,
  so the other configuration files can stay mounted read-only.

### Docker Compose with Traefik

`packaging/compose/` in the source repository holds a Compose project that
runs the image behind [Traefik](https://traefik.io/traefik/) as reverse
proxy, so that everything is reachable on the standard ports with TLS:

| Address | What |
|---|---|
| `https://<host>/` | Web UI and REST API (`/ui`, `/api`; `/` leads to the UI). Plain HTTP requests for them are redirected to HTTPS. |
| `http://<host>/<publication>` and `https://<host>/<publication>` | The published repositories, for `dnf` and `apt`. |
| `https://<host>:10443/` | Traefik's own dashboard, behind a login of its own. |

Files:

| File | Purpose |
|---|---|
| `docker-compose.yml` | The two services, their network and the routing rules (labels). |
| `conf.d/50-compose.yaml` | Rustyrepo settings of this setup; mounted into `/etc/rustyrepo/conf.d`. |
| `traefik/dynamic/tls.yaml` | The certificate Traefik uses. |
| `certs/tls.crt`, `certs/tls.key` | Your certificate (with its chain) and key. You provide them. |
| `traefik/dashboard-users` | Logins for the Traefik dashboard (htpasswd format). You create it. |

```sh
cd packaging/compose                              # or a copy of this directory
htpasswd -nB admin > traefik/dashboard-users      # asks for the dashboard password
cp /path/to/fullchain.pem certs/tls.crt
cp /path/to/privkey.pem   certs/tls.key
$EDITOR conf.d/50-compose.yaml                    # who may log in as root
docker compose up -d
docker compose exec -T rustyrepo rustyrepo root reset-password    # reads the password from standard input
docker compose exec rustyrepo rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
```

Notes:

- `traefik/dashboard-users` must exist before the first start; otherwise
  Docker creates a directory with that name and the dashboard stays locked.
  `htpasswd` is in the package `apache2-utils` (Debian, Ubuntu) or
  `httpd-tools` (EL).
- Without `certs/tls.crt` and `certs/tls.key` Traefik answers with a
  self-signed certificate, which is enough for a first look. For
  certificates from Let's Encrypt, configure a certificate resolver as
  described in the Traefik documentation instead of `tls.yaml`.
- The UI and the repositories share one host name. Requests for `/`, `/ui`
  and `/api/` go to the admin listener, everything else to the content
  listener, so publications must not be called `ui` or `api`. To use two
  host names instead, replace the path rules in `docker-compose.yml` by
  `Host(...)` rules.
- The ports 8080 and 8081 of the container are not published; `/metrics`,
  `/healthz` and `/readyz` of the admin listener are not routed and stay
  reachable only inside the Compose network.
- `conf.d/50-compose.yaml` names Traefik's network in
  `auth.trusted_proxies`. Rustyrepo then takes the client address from the
  `X-Forwarded-For` header that Traefik sets: for `auth.root.allow`, login
  rate limits, the audit log and for publications with `access.allow`. Keep
  the subnet there and in `docker-compose.yml` the same.
- The break-glass account `root` is limited to the networks in
  `auth.root.allow`; the file starts with the private IPv4 ranges. Narrow
  it down.
- Traefik reads the container labels through the Docker socket (mounted
  read-only). Access to that socket is equivalent to root on the host; use a
  socket proxy if Traefik should not have it.
- Apply changes of the configuration with
  `docker compose exec rustyrepo rustyrepo reload`. Upgrade with
  `docker compose pull && docker compose up -d`.

## 3. File layout and the systemd unit

| Path | Contents |
|---|---|
| `/usr/bin/rustyrepo` | The single binary (CLI and daemon). |
| `/etc/rustyrepo/conf.d/*.yaml` | Configuration: daemon settings and declared remotes, repositories and signing keys. The packages install `00-rustyrepo.yaml`; your settings go into further files. |
| `/etc/rustyrepo/master.key` | Master key (base64, 32 bytes). Encrypts upstream passwords, tokens and signing keys in the database. |
| `/var/lib/rustyrepo/` | `data_dir`, owned by `rustyrepo`. |
| `<data_dir>/rustyrepo.db` (+ `-wal`, `-shm`) | SQLite database (WAL mode) unless `database` is set. |
| `<data_dir>/pool/sha256/` | Content-addressed blobs (read-only files). |
| `<data_dir>/trees/` | Materialised publication trees (hardlinks into the pool). |
| `<data_dir>/public/` | Content root: one symlink per publication path, pointing into `trees/`. |
| `<data_dir>/staging/<remote>/` | rsync staging copy per `rsync://`/`ssh://` remote (hardlinked with the pool), pinned SSH host keys. |
| `<data_dir>/tmp/` | Downloads in progress. |
| `<data_dir>/logs/jobs/<id>.log` | Job logs. |
| `<data_dir>/daemon.pid` | Process id of the running daemon; removed when it stops. `rustyrepo reload` reads it. |
| `<data_dir>/reload-status.json` | Result of the daemon's last reload; `rustyrepo reload` reads it. |
| `<data_dir>/.lock`, per-repository locks | Coordinate the CLI and the daemon. |
| `/var/log/rustyrepo/` | Log file of the daemon if `log.file` is set (created by the unit, 0750 `rustyrepo`). Not used by default: the log goes to the journal. |
| `/etc/logrotate.d/rustyrepo` | Rotates `/var/log/rustyrepo/*.log` and reloads the daemon afterwards. |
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
```yaml
# /etc/rustyrepo/conf.d/50-site.yaml
data_dir: /srv/rustyrepo
database: /var/lib/rustyrepo/rustyrepo.db
```

The exported directory must be owned by the `rustyrepo` user (same uid on the
server) and must not be squashed to `nobody`. Add the mount to the unit, see
below.

### The systemd unit

`rustyrepo.service` runs `/usr/bin/rustyrepo -c /etc/rustyrepo/conf.d serve`
as `rustyrepo:rustyrepo` with `Type=notify` (ready once both listeners are
bound). `systemctl reload rustyrepo` runs
`/usr/bin/rustyrepo -c /etc/rustyrepo/conf.d reload`
([section 5](#applying-changes-rustyrepo-reload)). On stop, running jobs get
60 seconds to finish, then they are cancelled (`TimeoutStopSec=120`).
`Restart=on-failure`, `UMask=0027`, `LimitNOFILE=65536`.

The unit is sandboxed: `ProtectSystem=strict` with write access only to
`/var/lib/rustyrepo` and `/var/log/rustyrepo` (`LogsDirectory=rustyrepo`,
which systemd creates with mode 0750), `/etc/rustyrepo` read-only,
`ProtectHome=yes`, `PrivateTmp=yes`, no capabilities, a system call filter
and `MemoryDenyWriteExecute=yes`. Consequences:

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
  Put upstream password files, client certificates, SSH keys, trusted GPG
  keys and signing key files below `/etc/rustyrepo` (group `rustyrepo`, mode
  0640) or in system locations such as `/etc/pki/rpm-gpg` or
  `/usr/share/keyrings`.
- A `log.file` outside `/var/log/rustyrepo` needs its directory in
  `ReadWritePaths=` (drop-in as above).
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
and `version` do not switch. A consequence: files given to such a command
(for example the key file of `rustyrepo key import`) must be readable by the
`rustyrepo` user, or be passed on standard input.

Commands write their messages as text to standard error, whatever
`log.format` says; only the daemon (`serve`) uses the configured log format
and target.

From other machines, use the API with `--server` (or `RUSTYREPO_SERVER`) and
a token; see [auth.md](auth.md):

```sh
export RUSTYREPO_SERVER=https://rustyrepo.example.com
rustyrepo login -u alice
rustyrepo status
```

Global options of every command: `-c/--config` (env `RUSTYREPO_CONFIG`;
a directory of YAML files or a single file, default `/etc/rustyrepo/conf.d`),
`--json` (machine-readable output), `--server` (env `RUSTYREPO_SERVER`; the
token comes from `RUSTYREPO_TOKEN` or the stored login).

Commands:

| Command | Purpose |
|---|---|
| `init` | Create the data directory, database and master key. |
| `config check` | Validate the configuration and print the merged result. |
| `reload` | Make the running daemon re-read the configuration (on the server only). |
| `apply [-f PATH] [--dry-run]` | Create or update the declared signing keys, remotes and repositories. |
| `export [--toml]` | Print the current remotes and repositories as YAML for the configuration directory. |
| `remote`, `repo`, `key` | Show, test and delete remotes and repositories; manage signing keys. |
| `sync`, `upload`, `remove` | Synchronise repositories; add and remove uploaded packages. |
| `snapshot`, `publication`, `publish`, `unpublish` | Snapshots and publications. |
| `gc`, `verify`, `usage`, `closure`, `import` | Maintenance, disk usage, dependency closure, import of existing trees. |
| `job`, `status` | Jobs and their logs; daemon status. |
| `createrepo` | Generate rpm-md metadata for a directory (offline, like `createrepo_c`). |
| `serve` | Run the daemon. |
| `token`, `login`, `logout`, `root`, `auth`, `session`, `content-user` | Authentication, see [auth.md](auth.md). |
| `health`, `version` | Readiness check of the local daemon; version. |

`rustyrepo <command> --help` shows the arguments.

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
rustyrepo config check                     # validate, print the merged configuration
rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
rustyrepo apply --dry-run                  # the declarations in conf.d
rustyrepo apply
rustyrepo sync --all
systemctl enable --now rustyrepo
```

The daemon applies the declarations itself at every start and reload, so
`apply` is only needed here because the first sync runs before the daemon.

## 5. Configuration (`/etc/rustyrepo/conf.d`)

Source of truth: `crates/rr-core/src/config.rs`,
`crates/rr-core/src/auth_config.rs` and `crates/rr-core/src/config_load.rs`.
Annotated example:
[packaging/conf.d/00-rustyrepo.yaml](../packaging/conf.d/00-rustyrepo.yaml).

### The configuration directory

The configuration is a directory of YAML files, `/etc/rustyrepo/conf.d`.
Every file in it whose name ends in `.yaml` or `.yml` is read, in the order
of the file names, and the files are merged into one document:

- mappings are merged key by key;
- scalars and lists are replaced by the value of the later file (lists are
  not appended to);
- hidden files (names starting with `.`) and files with other endings, such
  as `.dpkg-old`, `.rpmsave` or `.swp`, are ignored. Subdirectories are not
  read.

The packages install `00-rustyrepo.yaml`. Leave it as it is and put your
settings into further files with a higher number, for example
`50-site.yaml`; package upgrades then never conflict with local changes.
This is also the intended pattern for configuration management (Puppet,
Ansible): one file per concern, such as `20-auth.yaml` for the login
settings and one file per remote or repository.

Example: with these two files

```yaml
# /etc/rustyrepo/conf.d/00-rustyrepo.yaml (excerpt)
log:
  format: json
  level: info
auth:
  session_idle: 8h
  root:
    allow: [127.0.0.0/8, "::1/128"]
```
```yaml
# /etc/rustyrepo/conf.d/50-site.yaml
log:
  level: debug
auth:
  root:
    allow: [127.0.0.0/8, "::1/128", 10.1.2.0/24]
```

the daemon logs JSON at level `debug`, `auth.session_idle` stays `8h`, and
`auth.root.allow` is the list of `50-site.yaml` (the whole list is replaced,
so the loopback networks are repeated there).

Rules for the content:

- Unknown keys and values of the wrong type are errors (typos are not
  silently ignored). The message names the file that set the key:
  `invalid configuration in /etc/rustyrepo/conf.d/50-site.yaml: log.formatt: unknown field ...`.
  Errors found after merging, such as an invalid duration or a repository
  that refers to nothing, name the directory and the setting.
- Durations are a number with one unit: `s`, `m` (or `min`), `h`, `d` or `w`
  (`90s`, `15m`, `480min`, `12h`, `7d`). Combinations such as `1h30m` are not
  accepted.
- Cron expressions have five fields (`minute hour day-of-month month
  day-of-week`) with `*`, numbers, ranges, steps, lists, month and weekday
  names, and `@hourly`, `@daily`/`@midnight`, `@weekly`, `@monthly`,
  `@yearly`/`@annually`. They are evaluated in the system time zone. Quote
  them in YAML (`"30 3 * * *"`).
- Files that hold secrets or name secret files should have mode 0640
  `root:rustyrepo`, like the packaged file.

Besides the daemon settings described in this section, the files may declare
remotes, repositories and signing keys; see
[section 6](#6-remotes-repositories-and-signing-keys).

`-c/--config` (or `RUSTYREPO_CONFIG`) selects another directory, or a single
file. A single TOML file is still accepted (`-c file.toml`, with the same
keys as TOML tables), and if `/etc/rustyrepo/conf.d` does not exist, an
existing `/etc/rustyrepo/rustyrepo.toml` is used. Likewise
`rustyrepo apply -f file.toml` reads `[[remote]]` and `[[repository]]`
tables and `rustyrepo export --toml` prints them. This guide describes only
the YAML directory.

### Checking: `rustyrepo config check`

```sh
rustyrepo config check
```

validates the configuration and prints the merged, effective configuration
as YAML on standard output, including defaults and declarations. The files
that were read are listed on standard error. An invalid configuration gives
a non-zero exit code and an error that names the file (or the directory)
and the key. The
command reads only the configuration files: key, password and certificate
files named in them are not opened.

### Applying changes: `rustyrepo reload`

The daemon reads the configuration when it starts and whenever it is told to
reload:

```sh
rustyrepo reload              # or: systemctl reload rustyrepo
```

```text
create     repository  extra
configuration reloaded (pid 1234)
```

Run `rustyrepo reload` on the server, as root or as the daemon's user (it
does not work with `--server`). It

1. reads and validates the configuration. If it is invalid, the command
   ends with a non-zero exit code and the error of `config check`; the
   daemon is not touched;
2. checks the declarations against the database (a dry run of `apply`);
3. sends `SIGHUP` to the daemon (process id in `<data_dir>/daemon.pid`);
4. waits up to 60 seconds for the daemon's result
   (`<data_dir>/reload-status.json`) and prints what was created or updated
   and `configuration reloaded (pid N)`.

The exit code is 0 only if the daemon reloaded successfully. It is non-zero
if the configuration is invalid, the daemon is not running, the daemon
reports an error, or no result arrives in time. That makes the command
usable as the refresh command of configuration management, for example in
Puppet:

```puppet
file { '/etc/rustyrepo/conf.d/50-site.yaml':
  owner  => 'root',
  group  => 'rustyrepo',
  mode   => '0640',
  source => 'puppet:///modules/profile/rustyrepo/50-site.yaml',
  notify => Service['rustyrepo'],
}
service { 'rustyrepo':
  ensure  => running,
  enable  => true,
  restart => '/usr/bin/rustyrepo reload',
}
```

`systemctl reload rustyrepo` runs the same command (`ExecReload`); its
messages are in `systemctl status rustyrepo` and the journal. A plain
`kill -HUP <pid>` or, for the container, `docker kill -s HUP rustyrepo` also
reloads; errors then appear only in the daemon's log
(`configuration reload failed: ...`).

What a reload does:

| Setting | On reload |
|---|---|
| `log.level`, `log.format`, `log.file` | Take effect. The log file is reopened, also if nothing changed (log rotation). |
| `auth.*` (sessions, `root`, LDAP, OIDC, lockout) | Take effect. Counters of failed logins and logins in progress are kept. Existing sessions keep their absolute end; the idle timeout applies as newly configured. |
| `scheduler.*`, `sync.*` | Take effect. |
| `content.directory_listing` | Takes effect. |
| `remotes`, `repositories`, `signing_keys` | Applied (created or updated), see [section 6](#6-remotes-repositories-and-signing-keys). |
| `data_dir`, `database`, `master_key` | **Restart needed.** |
| `content.listen`, `content.tls`, `admin.listen`, `admin.tls` | **Restart needed.** |

If a setting that needs a restart was changed, the reload still succeeds:
the daemon keeps the running value, and `rustyrepo reload` prints a warning
such as `warning: content.listen/tls changed; restart the daemon for it to
take effect`. Use `systemctl restart rustyrepo` for those; running jobs get
60 seconds to finish.

If the daemon cannot use the new settings (for example an LDAP CA file that
cannot be read, or a log file that cannot be opened), it keeps the old ones
and reports the error. If the settings are fine but a declaration cannot be
applied, the settings are in effect and the error is reported; the exit code
is non-zero in both cases.

### Reference

The tables use dotted names: `log.level` is the key `level` in the mapping
`log`.

### Top level

| Key | Default | Meaning |
|---|---|---|
| `data_dir` | `/var/lib/rustyrepo` | Root of all state: pool, trees, public, staging, tmp, job logs. One file system. |
| `database` | `<data_dir>/rustyrepo.db` | SQLite database file. |
| `master_key` | `/etc/rustyrepo/master.key` | Master key file; created by `rustyrepo init`. Back it up separately from the database. |

### `log`

| Key | Default | Meaning |
|---|---|---|
| `format` | `json` | Format of the daemon's log: `json` (one JSON object per line) or `text`. See [Logging](#10-logging). |
| `level` | `info` | Filter directive, e.g. `debug` or `rustyrepo=debug,info`. The environment variable `RUSTYREPO_LOG` overrides it. |
| `file` | none | Log file of the daemon, e.g. `/var/log/rustyrepo/rustyrepo.log`. Not set: standard output (the journal under systemd, `docker logs` in the container). |
| `job_log_retention_days` | `90` | Jobs older than this and their log files are deleted by garbage collection. `0` keeps them forever. |

### `content` and `admin`

Both mappings have the same keys. The content listener serves the
publications; the admin listener serves the web UI (`/ui/`), the REST API
(`/api/v1`), `/metrics`, `/healthz` and `/readyz`.

| Key | Default | Meaning |
|---|---|---|
| `listen` | content: `0.0.0.0:8080`, admin: `127.0.0.1:8081` | Address and port. For IPv6 use `"[::]:8080"`. Restart needed. |
| `tls` | none | A mapping with `cert` and `key` (PEM files) enables HTTPS (HTTP/2 and HTTP/1.1). Certificates are read at start. Restart needed. |
| `directory_listing` | `false` | HTML listings of directories on the content listener (the packaged configuration turns them on). Has no effect on the admin listener. |

Note: the `listen` defaults apply when no file has a `content` or `admin`
mapping at all. If one is present, `listen` must be set in it (in any of the
files; the packaged `00-rustyrepo.yaml` does).

```yaml
# /etc/rustyrepo/conf.d/30-listeners.yaml
content:
  listen: "[::]:8443"
  tls:
    cert: /etc/rustyrepo/tls/cert.pem
    key: /etc/rustyrepo/tls/key.pem
```

Keep the admin listener on loopback, or on a trusted network with TLS; see
[security.md](security.md).

### `sync`

| Key | Default | Meaning |
|---|---|---|
| `max_parallel_jobs` | `2` | Jobs that run at the same time (at most one per repository; `gc` and `verify` run alone). |
| `downloads_per_sync` | `8` | Concurrent downloads per sync, unless the remote sets `downloads`. |
| `rsync_binary` | `rsync` | rsync executable for `rsync://` and `ssh://` remotes. |
| `user_agent` | `rustyrepo/<version>` | HTTP `User-Agent` header. |

### `scheduler`

| Key | Default | Meaning |
|---|---|---|
| `missed_runs` | `run-once` | When the daemon was down at a scheduled time: `run-once` runs once after the start, `skip` waits for the next time. |
| `jitter` | `0s` | Delays each repository's scheduled sync by a stable offset between 0 and this value, to spread load on upstreams. Not applied to maintenance and verification. The shipped example sets `5m`. |
| `maintenance` | `"30 3 * * *"` | Cron expression for garbage collection and job log retention. `""` disables it. |
| `verify` | `"0 4 * * 0"` | Cron expression for pool verification (re-hashes every blob). `""` disables it. |

### `auth`, `auth.root`, `auth.ldap`, `auth.oidc`

Meaning and examples are in [auth.md](auth.md). Keys and defaults:

| Key | Default | Meaning |
|---|---|---|
| `auth.public_url` | none | Admin listener URL as browsers see it; required for OIDC. |
| `auth.session_idle` | `8h` | A login ends after this long without a request (how long a user stays logged in). |
| `auth.session_lifetime` | `12h` | Absolute lifetime of a web session, whatever the activity. |
| `auth.secure_cookies` | `true` | `Secure` flag on session cookies. Set `false` only for plain HTTP on hosts other than localhost. |
| `auth.max_token_lifetime` | `90d` | Longest lifetime of a personal API token. |
| `auth.max_failures` | `5` | Failed password logins per user and per address before a lockout. |
| `auth.lockout` | `15m` | Longest lockout; it doubles with each further failure. |
| `auth.trusted_proxies` | `[]` | CIDRs of reverse proxies whose `X-Forwarded-For` is trusted. |
| `auth.root.allow` | `[127.0.0.0/8, "::1/128"]` | Networks the break-glass account may log in from. |
| `auth.root.session_lifetime` | `auth.session_lifetime` | Absolute lifetime of a `root` session, if it should be shorter (e.g. `15m`). |
| `auth.root.webhook` | none | URL that receives a JSON POST on every `root` login attempt. |
| `auth.ldap.kind` | required | `active-directory` (also Samba AD) or `openldap`. |
| `auth.ldap.urls` | required | `ldaps://` or `ldap://` URLs, several for failover. |
| `auth.ldap.starttls` | `false` | StartTLS on `ldap://` URLs. |
| `auth.ldap.allow_plaintext` | `false` | Allow `ldap://` without StartTLS to non-loopback hosts. |
| `auth.ldap.ca_file` | system store | CA certificates (PEM) of the directory. |
| `auth.ldap.bind_dn`, `auth.ldap.bind_password_file` | anonymous | Service account for searches (both or neither). |
| `auth.ldap.user_base` | required | Search base for users. |
| `auth.ldap.user_filter` | by `kind` | Must contain `{username}`. |
| `auth.ldap.group_lookup` | AD: `nested`, OpenLDAP: `member-of` | `member-of`, `search` or `nested` (AD only). |
| `auth.ldap.group_base` | `user_base` | Base for group searches. |
| `auth.ldap.group_filter` | `(\|(member={dn})(uniqueMember={dn})(memberUid={username}))` | Filter for `group_lookup: search`. |
| `auth.ldap.roles` | required | A mapping with the lists `admin`, `operator` and `viewer`: groups per role. |
| `auth.ldap.timeout` | `10s` | LDAP operation timeout. |
| `auth.ldap.cache` | `5m` | How long a personal token's directory check is cached. |
| `auth.oidc.issuer` | required | Issuer URL. |
| `auth.oidc.client_id` | required | Client id. |
| `auth.oidc.client_secret_file` | none | For confidential clients. |
| `auth.oidc.scopes` | `[openid, profile, email]` | Requested scopes. |
| `auth.oidc.username_claim` | `preferred_username` | Claim with the user name. |
| `auth.oidc.roles_claim` | `groups` | Claim with groups or roles; dotted paths allowed (`realm_access.roles`). |
| `auth.oidc.roles` | required | Claim values per role. |
| `auth.oidc.display_name` | `"Single sign-on"` | Label of the login button. |
| `auth.oidc.ca_file` | system store | CA certificates of the identity provider. |

Session timeouts: a web session ends when it was idle for
`auth.session_idle` (default 8 hours, that is 480 minutes), and at the
latest `auth.session_lifetime` after the login (default 12 hours). To keep
users logged in for a working week unless they are idle for a day:

```yaml
# /etc/rustyrepo/conf.d/20-auth.yaml
auth:
  session_idle: 24h
  session_lifetime: 7d
  root:
    session_lifetime: 15m
```

Both take effect with `rustyrepo reload`; see [auth.md](auth.md#web-ui-sessions).

### Environment variables

| Variable | Meaning |
|---|---|
| `RUSTYREPO_CONFIG` | Configuration directory or file (same as `-c`). |
| `RUSTYREPO_LOG` | Overrides `log.level`. |
| `RUSTYREPO_SERVER` | Daemon URL for remote commands (same as `--server`). |
| `RUSTYREPO_TOKEN` | API token for remote commands. |
| `RUSTYREPO_ROOT_PASSWORD_FILE` | Container image only: break-glass password file applied at start. |
| `MIMALLOC_PURGE_DELAY` | Allocator tuning of the static build, see [Performance](#13-performance). |

## 6. Remotes, repositories and signing keys

Remotes, repositories (with their publications) and signing keys are stored
in the database. There are two ways to manage them:

- **declare them in the configuration directory**; the daemon creates and
  updates them at every start and reload. This is the way to go with
  configuration management;
- create and change them with the CLI, the [REST API](api.md) or the web UI.

Source of truth for the fields: `crates/rr-core/src/model.rs`.

### Declarations in the configuration

The configuration files may contain the top-level keys `remotes`,
`repositories` and `signing_keys`. Each is a mapping from the name to the
definition:

```yaml
# /etc/rustyrepo/conf.d/60-rocky9-baseos.yaml
remotes:
  rocky9-baseos:
    type: rpm
    url: https://download.rockylinux.org/pub/rocky/9/BaseOS/x86_64/os/
    gpg_keys: [/etc/pki/rpm-gpg/RPM-GPG-KEY-Rocky-9]

repositories:
  rocky9-baseos:
    remotes: [rocky9-baseos]
    schedule: "0 2 * * *"
    publications:
      - path: rocky/9/BaseOS/x86_64/os
        follow: latest
```

Because mappings merge by key, each remote or repository can have its own
file, and a later file can change a single field of a definition made in an
earlier one:

```yaml
# /etc/rustyrepo/conf.d/90-override.yaml
repositories:
  rocky9-baseos:
    schedule: "30 5 * * *"
```

A list of definitions that each carry a `name` is accepted in place of the
mapping, and the singular keys `remote`, `repository` and `signing_key` are
aliases. A name must not be defined twice within one file.

```sh
rustyrepo config check        # shows the merged declarations
rustyrepo apply --dry-run     # create/update/unchanged against the database
rustyrepo reload              # the daemon applies them
```

How declarations are applied (at daemon start, on reload, and by
`rustyrepo apply`):

- Declared remotes and repositories are created or updated. Nothing is
  deleted because it is absent from the files: delete with
  `rustyrepo repo delete` and `rustyrepo remote delete` (or the API or web
  UI), and remove the declaration, otherwise the object comes back.
- The declarations are applied again at every start and reload. Changes
  made in the web UI or through the API are written to the configuration
  directory as well, so that they stay (next section). A change made with
  `rustyrepo apply -f` on the server, without the daemon, is not: it is
  overwritten at the next reload or start if the object is declared.
  Objects that are not declared are left alone.
- A repository's publications are replaced by the declared list:
  publications that are no longer listed are unpublished.
- Signing keys named in `signing_key` must exist (`rustyrepo key generate`,
  `rustyrepo key import`) or be declared under `signing_keys`.
- Publication paths must not overlap (one may not contain another), also
  across repositories.
- Inline secrets (`password`, `token`) are encrypted with the master key
  before they are stored. `export` prints them as `<redacted>`; applying a
  definition with `<redacted>` keeps the stored value. Prefer
  `password_file`/`token_file`, so that the configuration files hold no
  secrets.
- Names of remotes, repositories and signing keys: letters, digits, `-`,
  `_`, `.`; at most 100 characters; not starting with `.`.
- Changes take effect for the next job; the daemon picks up schedule and
  access changes within a minute.
- If a declaration cannot be applied when the daemon starts (for example a
  key file is missing), the error is logged and the daemon starts anyway
  with what is in the database. On `rustyrepo reload` the error is reported
  and the exit code is non-zero.

### Changes made in the web UI or through the API

When the daemon runs with a configuration directory, it keeps one file in
it for itself: `zz-rustyrepo-managed.yaml`. Whenever a remote or repository
is created or changed in the web UI or through the API (`POST /api/v1/apply`,
also `rustyrepo apply --server`), its definition is written there. The
configuration directory therefore stays the complete description of the
system, and a reload does not undo what was done in the UI.

```yaml
# /etc/rustyrepo/conf.d/zz-rustyrepo-managed.yaml (written by rustyrepo)
repositories:
  rocky9-baseos:
    remotes: [rocky9-baseos]
    strategy: mirror
    schedule: 30 5 * * *
    publications:
      - path: rocky/9/BaseOS/x86_64/os
        follow: latest
```

- The file is read last, whatever the other files are called, and a
  definition in it replaces the definition of the same name in the other
  files **as a whole** (it is not merged key by key). After a repository was
  edited in the UI, later changes to its definition in, say, a file managed
  by Puppet have no effect; the daemon logs which definitions are replaced
  at every start and reload.
- To hand an object back to the other files, move the change into them,
  delete its entry from `zz-rustyrepo-managed.yaml` and run
  `rustyrepo reload`. With Puppet or Ansible, do not let the tool purge or
  manage this file.
- The file may only contain `remotes` and `repositories`. Settings in it are
  rejected, so that the daemon cannot change its own settings (listeners,
  authentication).
- Passwords and tokens are not written to the file: they stay encrypted in
  the database and the file says `<redacted>`.
- Deleting in the UI or through the API removes the entry from the file. An
  object that another file declares cannot be deleted there (the next reload
  would create it again): the request is refused with the name of the file.
  Remove the declaration, reload, then delete.
- Unpublishing a path in the UI is temporary by design: the publication
  comes back when its repository is saved or the configuration is reloaded.
  To remove a publication for good, remove it from the repository.
- The daemon's user must be able to write the file. The packages create it
  with the right owner and allow the unit to write it (and nothing else
  below `/etc`). In a container, mount the configuration directory writable
  or mount a writable file at that path. If the file cannot be written, the
  change still takes effect and the UI shows a warning; it is then lost at
  the next reload if the object is declared in another file.
- With a single configuration file (`-c file.yaml` or the legacy TOML file)
  nothing is written back; declared objects are then overwritten by the
  file at every reload.

### `rustyrepo apply` and `rustyrepo export`

```sh
rustyrepo apply --dry-run             # the declarations of the configuration
rustyrepo apply
rustyrepo apply -f extra.yaml         # a YAML file, or a directory of YAML files
rustyrepo export > /etc/rustyrepo/conf.d/60-repos.yaml
```

- `apply` without `-f` applies the declarations of the configuration, as the
  daemon does on reload. With `-f PATH` it applies a YAML file with the same
  `remotes`, `repositories` and `signing_keys` keys, or a directory of such
  files (merged like the configuration directory). `--dry-run` prints
  `create`, `update` or `unchanged` per object without changing anything.
- With `--server`, `apply` needs `-f` and sends the file to the daemon;
  `signing_keys` are not accepted through the API, because the key files are
  paths on the server.
- `export` prints the remotes and repositories in the database as YAML,
  `remotes:` and `repositories:` by name with secrets redacted, in the form
  the configuration directory expects. Use it to move objects created in the
  web UI into files, or to keep the state in version control.

### `remotes.<name>`

| Key | Default | Meaning |
|---|---|---|
| (name) | required | The key of the mapping: the name, referenced by repositories. |
| `type` | required | `rpm` or `deb`. |
| `url` | required | Base URL: `https://`, `http://`, `file://`, `rsync://` or `ssh://user@host/path`. For RPM the directory that contains `repodata/`; for APT the archive root that contains `dists/`. |
| `mirrors` | `[]` | Further base URLs with the same content, tried on failure. |
| `mirrorlist` | none | URL of a mirrorlist (one base URL per line). |
| `metalink` | none | URL of a metalink document. |
| `auth` | none | Basic: `type: basic`, `username`, and `password` or `password_file` (exactly one). Bearer: `type: bearer`, and `token` or `token_file`. Basic auth also works for rsync daemons. |
| `tls` | none | A mapping with `client_cert`, `client_key` (PEM) and `ca_cert` (additional trusted CAs). |
| `proxy` | none | HTTP(S) proxy URL. |
| `gpg_keys` | `[]` | Trusted keys for the metadata signature (`repomd.xml.asc`, `InRelease`/`Release.gpg`). If set, a valid signature is required. |
| `downloads` | `sync.downloads_per_sync` | Parallel downloads for this remote. |
| `bandwidth_limit` | none | Bytes per second: `500K`, `20M`, `1G` or a number. |
| `timeout` | `5m` | Per-request read timeout. |
| `retries` | `4` | Retries for transient errors (exponential backoff, up to 60 s). |
| `ssh_key` | none | SSH private key for `ssh://` remotes (readable only by `rustyrepo`). |
| `ssh_known_hosts` | pin on first use | `known_hosts` file for `ssh://` remotes. Without it, new host keys are accepted and pinned in the staging directory. |
| `treeinfo` | `false` | RPM: also mirror installer images listed in `.treeinfo`. |
| `on_inaccessible` | `fail` | Packages upstream refuses (401/403/404/410): `fail` fails the sync, `skip` leaves them out (strategies `prune` and `rebuild`). See [vendor-repositories.md](vendor-repositories.md). |
| `recheck_inaccessible` | `7d` | How long skipped packages are not requested again. |
| `max_inaccessible` | none | Safeguard: maximum skipped packages, a count (`25`) or a percentage (`"60%"`). |
| `suites` | required for APT | APT suites, e.g. `[trixie, trixie-updates]`. |
| `components` | all in `Release` | APT components. |
| `architectures` | all in `Release` | APT architectures (`all` is always included). |
| `sources` | `false` | APT: also mirror source packages. |

### `repositories.<name>`

| Key | Default | Meaning |
|---|---|---|
| (name) | required | The key of the mapping: the repository name. |
| `type` | from the remotes | `rpm` or `deb`; required without remotes. All remotes must have the same type. |
| `os` | guessed | Operating system the packages are for, e.g. `debian`, `ubuntu`, `almalinux`, `rockylinux`, `redhat`, `centos`, `fedora`, `opensuse`, `suse`. Only used for the logo next to the name in the web UI, which otherwise guesses from the names, the upstream URL and the publication paths. |
| `remotes` | `[]` | Remote names. `mirror` and `prune` take exactly one; RPM `rebuild` takes several in priority order; `hosted` takes none. |
| `sources` | `[]` | `[upload]` lets a `rebuild` repository accept uploaded packages as well. Not needed for `hosted`. |
| `strategy` | `mirror` | `mirror`, `prune`, `rebuild` or `hosted` ([below](#strategies)). |
| `resign` | `false` | `mirror` only: replace the upstream metadata signature with ours. Needs `signing_key`. |
| `signing_key` | none | Signing key name. Required for `prune`, `resign`; used by `rebuild` and `hosted` (without it their metadata is not signed). |
| `filters` | none | Package selection (below). `prune` and `rebuild` only. |
| `schedule` | none | Cron expression; the daemon syncs the repository at these times. |
| `retention` | `snapshots: 10` | Snapshots to keep. Older ones are deleted after a sync; published snapshots are always kept. |
| `publications` | `[]` | Publications (below). |
| `upload_gpg_keys` | `[]` | RPM uploads must be signed by one of these keys. Not supported for APT. |
| `apt` | see below | APT `rebuild` and `hosted`: properties of the generated repository. |

#### Strategies

Which strategy fits depends on where the packages come from:

| Packages come from | Strategies |
|---|---|
| one remote | `mirror`, `prune`, `rebuild` (RPM) |
| several remotes, or remotes and uploads (RPM) | `rebuild` |
| uploads only | `hosted` |

The web UI offers only the strategies and fields that fit the choices made
before.

| Strategy | What it does | Constraints |
|---|---|---|
| `mirror` | Byte-identical copy of the upstream repository with its metadata and signature. With `resign: true` the metadata signature is replaced by ours. | One remote, no uploads, no filters. Any inaccessible package fails the sync. |
| `prune` | Keeps the packages that pass the filters and that upstream lets us download; rewrites the metadata for exactly that set and signs it with our key. RPM: primary, filelists, other, updateinfo and modules are pruned; sqlite databases, zchunk files and delta RPM metadata are dropped. APT: `Contents`, `dep11` and `cnf` indices are dropped. | One remote, no uploads, `signing_key` required. |
| `rebuild` | Generates the metadata from the package headers. RPM: from several remotes (a package is taken from the first remote that has it; updateinfo, comps and modules are merged) and/or uploads. | APT `rebuild` cannot have remotes; use `prune` to filter an APT upstream and `hosted` for your own packages. |
| `hosted` | A repository of your own packages: no upstream, the metadata is generated from the uploaded files (RPM and APT). Every upload or removal creates a snapshot at once. All uploaded versions of a package stay in the repository until they are removed, so clients can install or go back to an older version ([Upload and remove packages](#upload-and-remove-packages)). | No remotes; `type` is required. |

A repository without remotes that was defined as `strategy: rebuild` with
`sources: [upload]` (the spelling before `hosted` existed) keeps working
and behaves the same.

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
| `follow` | `latest`: follows the newest snapshot after every sync. Omitted: pinned; it stays empty until a snapshot is promoted with `rustyrepo publish`. |
| `access` | A mapping with `allow` (client networks, e.g. `[10.0.0.0/8, 2001:db8::/32]`) and/or `users` (content users, HTTP basic auth, `rustyrepo content-user set`). If both are given, a client must pass both. |

`apt` (APT `hosted`):

| Key | Default | Meaning |
|---|---|---|
| `suite` | `stable` | Suite and codename of the generated repository. |
| `component` | `main` | Component uploads go into. |
| `architectures` | `[amd64]` | Architectures to publish; `all` packages appear in each. |
| `origin`, `label` | none | `Origin` and `Label` fields of the `Release` file. |

### Example

```yaml
# /etc/rustyrepo/conf.d/60-repos.yaml
remotes:
  # Rocky Linux BaseOS, byte-identical, synced nightly.
  rocky9-baseos:
    type: rpm
    url: https://download.rockylinux.org/pub/rocky/9/BaseOS/x86_64/os/
    gpg_keys: [/etc/pki/rpm-gpg/RPM-GPG-KEY-Rocky-9]
    bandwidth_limit: 50M

  # EPEL, only x86_64 and the newest two versions, re-signed.
  epel9:
    type: rpm
    url: https://dl.fedoraproject.org/pub/epel/9/Everything/x86_64/

  # Debian trixie main, amd64, over rsync.
  debian:
    type: deb
    url: rsync://ftp.de.debian.org/debian/
    suites: [trixie, trixie-updates]
    components: [main]
    architectures: [amd64]
    gpg_keys: [/usr/share/keyrings/debian-archive-keyring.gpg]

repositories:
  rocky9-baseos:
    remotes: [rocky9-baseos]
    schedule: "0 2 * * *"
    retention:
      snapshots: 14
    publications:
      - path: rocky/9/BaseOS/x86_64/os
        follow: latest
      - path: rocky/9/BaseOS/x86_64/prod      # pinned, promoted after tests

  epel9:
    remotes: [epel9]
    strategy: prune
    signing_key: repo
    filters:
      architectures: [x86_64]
      keep_newest: 2
      exclude: ["*-debuginfo"]
    schedule: "30 2 * * *"
    publications:
      - path: epel/9/x86_64
        follow: latest

  debian:
    remotes: [debian]
    schedule: "0 4 * * *"
    publications:
      - path: debian
        follow: latest

  # Internal RPM packages, uploaded by CI, signed with our key.
  internal-el9:
    type: rpm
    strategy: hosted
    signing_key: repo
    publications:
      - path: internal/el9
        follow: latest
        access:
          allow: [10.0.0.0/8]
```

### Signing keys

```sh
rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"   # --algo rsa4096 (default) or ed25519
rustyrepo key import legacy /etc/rustyrepo/keys/legacy.asc --passphrase-file /etc/rustyrepo/keys/legacy.pass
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

#### Importing an existing key

A key that clients already trust, for example the key of the repository
server Rustyrepo replaces, can be imported instead of generating a new one.
The fingerprint does not change, so clients need no new key.

```sh
install -d -o root -g rustyrepo -m 0750 /etc/rustyrepo/keys
gpg --armor --export-secret-keys ABCD1234 > legacy.asc
install -o root -g rustyrepo -m 0640 legacy.asc /etc/rustyrepo/keys/legacy.asc
rustyrepo key import legacy /etc/rustyrepo/keys/legacy.asc
shred -u legacy.asc /etc/rustyrepo/keys/legacy.asc     # the key is in the database now
```

- The file may be ASCII-armored or binary; `-` reads the key from standard
  input (`gpg --export-secret-keys ABCD1234 | rustyrepo key import legacy -`).
- For a key protected by a passphrase, give `--passphrase-file FILE`; without
  it the command asks for the passphrase on a terminal (not when the key
  comes from standard input). The passphrase unlocks the key once and is not
  stored: the key is kept in the database without passphrase, sealed with
  the master key like a generated key.
- Keys whose primary key only certifies and that sign with a subkey (the
  usual layout of keys made with `gpg`) work: signatures are made with the
  signing subkey.
- The import makes and verifies a test signature, so a key that cannot be
  used is refused at once.
- Other ways: the web UI (Signing keys, "Import an existing key": choose
  the file or paste the armored key, with an optional passphrase) and the
  API (`POST /api/v1/keys/import`, see [api.md](api.md)).

#### Declaring signing keys

Keys can be declared in the configuration, so that a new server gets its key
from configuration management:

```yaml
# /etc/rustyrepo/conf.d/40-signing-keys.yaml
signing_keys:
  repo:
    secret_key_file: /etc/rustyrepo/keys/repo.asc
    passphrase_file: /etc/rustyrepo/keys/repo.pass    # only for a protected key
  hsm:
    public_key_file: /etc/rustyrepo/keys/hsm-pub.asc
    command: gpg --batch --local-user ABCD1234 --armor
```

- A key has either `secret_key_file` (with an optional `passphrase_file`),
  or `public_key_file` and `command` for an external signer.
- A declared key is imported if no key of that name exists. If one exists
  with the same fingerprint, nothing happens. If one exists with another
  fingerprint, applying fails: keys are never replaced silently, because
  clients trust the old one. To replace a key on purpose, delete it first
  (`rustyrepo key delete`).
- The key file is read at every start and reload to compare the
  fingerprint, so it must stay in place and readable by the `rustyrepo`
  user (below `/etc/rustyrepo`, mode 0640 `root:rustyrepo`; the unit hides
  `/home` and `/root`). If the secret key should not remain on disk, import
  it once with `rustyrepo key import` and do not declare it.
- Removing a declaration does not delete the key.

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
- Roll back pinned publications. A publication with `follow: latest`
  returns to the newest snapshot at the next sync, even if upstream did not
  change. To hold a following publication, remove `follow` in its
  definition and apply it, or delete the bad snapshot after moving away
  from it.
- `unpublish` removes the publication; it comes back at the next `apply` or
  reload if it is still declared.
- Old trees are removed by garbage collection after one hour.

### Upload and remove packages

For repositories with `strategy: hosted`, or `strategy: rebuild` with
`sources: [upload]`:

```sh
rustyrepo upload internal-el9 ./build/*.rpm
rustyrepo upload --replace internal-el9 ./build/foo-1.0-1.el9.x86_64.rpm   # same file name, new content
rustyrepo repo uploads internal-el9
rustyrepo remove internal-el9 'foo-debuginfo*'      # path, or glob for file name, NEVRA or package name
```

Each upload or removal rebuilds the metadata and creates a snapshot right
away. Uploading an identical file is a no-op; a different file with the same
name needs `--replace`. With `--server`, the files are sent to the daemon.

Uploading a new version does not remove the older ones. The metadata lists
every uploaded version, so clients install the newest by default and can
still ask for another one:

```sh
apt list -a foo                  # every version the repository has
apt install foo=1.0-1            # install or go back to this version
dnf --showduplicates list foo
dnf install foo-1.0-1.el9        # or: dnf downgrade foo
```

(Tools like reprepro keep one version of a package per distribution, which
is why older versions disappear there.) Versions leave the repository only
when you remove them: `rustyrepo remove internal-debian 'foo_1.0-1_amd64.deb'`
or the "Uploads" tab of the repository in the web UI.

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
CLI does not check this. If the object is declared in a configuration file,
remove the declaration as well, or it is created again at the next reload
(the web UI and the API refuse such a deletion and name the file).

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
- **Maintenance** (`scheduler.maintenance`, default 03:30 daily): garbage
  collection with a grace period of one hour, job log retention.
- **Pool verification** (`scheduler.verify`, default Sunday 04:00): as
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

The daemon (`rustyrepo serve`) writes its log to standard output: the
journal under systemd (`journalctl -u rustyrepo`), the container log in the
image (`docker logs`). Settings (all take effect with `rustyrepo reload`):

```yaml
# /etc/rustyrepo/conf.d/10-log.yaml
log:
  format: json
  level: info
  file: /var/log/rustyrepo/rustyrepo.log
```

### Format

`log.format: json` (the default) writes one JSON object per line:

```json
{"timestamp":"2026-12-21T10:19:54.500376Z","level":"INFO","message":"rustyrepo daemon started","version":"0.1.0","target":"rustyrepo::serve"}
{"timestamp":"2026-12-21T10:19:57.444550Z","level":"INFO","message":"published","publication":"extra/el9","snapshot":1,"files":4,"target":"rr_sync::publish","span":{"job_id":1,"repo":"extra","name":"sync"},"spans":[{"job_id":1,"kind":"sync","repo":"extra","name":"job"},{"job_id":1,"repo":"extra","name":"sync"}]}
```

| Key | Meaning |
|---|---|
| `timestamp` | UTC, RFC 3339 with microseconds. |
| `level` | `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE`. |
| `message` | The message. A message of several lines stays inside this one record (newlines are escaped as `\n`), so one line is always one event. |
| `target` | The part of the program that wrote the event. |
| other top-level keys | The fields of the event, e.g. `publication`, `snapshot`, `files`. |
| `span`, `spans` | The context the event happened in: `span` is the innermost one, `spans` lists all from the outside in. Events of a job carry `job_id` and `repo` here. |

`log.format: text` writes lines for people instead:

```text
2026-12-21T10:23:41.126422Z  INFO rustyrepo daemon started version="0.1.0"
```

Other commands than `serve` always write text messages to standard error,
whatever the format setting.

### Level

`log.level` is a filter directive such as `info`, `debug` or
`rustyrepo=debug,info`. The environment variable `RUSTYREPO_LOG` overrides
it, for example `RUSTYREPO_LOG=debug rustyrepo sync epel9` for one command.
For the daemon, change `log.level` and reload.

### Log file and rotation

With `log.file` the daemon appends to that file instead of standard output.
The unit creates `/var/log/rustyrepo` (0750, `rustyrepo`) and allows writing
there; another directory needs `ReadWritePaths=` in a drop-in. The daemon
does not start if it cannot open the file.

The daemon reopens the file on every reload. The packages install
`/etc/logrotate.d/rustyrepo`, which rotates `/var/log/rustyrepo/*.log`
weekly, keeps eight compressed rotations and runs
`systemctl reload rustyrepo` afterwards. It has no effect as long as
`log.file` is not set.

### Job logs and audit log

- Each job also writes its own log to `<data_dir>/logs/jobs/<id>.log`
  (`rustyrepo job log`, live in the web UI), as plain text lines. Garbage
  collection deletes job logs older than `log.job_log_retention_days`.
- Login attempts of `root` are logged at WARN level; actions are recorded in
  the audit log in the database ([auth.md](auth.md)).

## 11. Backup and restore

What to back up:

| Item | Why |
|---|---|
| Master key (`master_key`) | Without it, upstream passwords, tokens and signing keys in the database cannot be decrypted. Store it separately from the database backup. |
| Database (`database`) | Configuration, snapshots, publications, signing keys (encrypted), users, tokens, audit log. |
| `/etc/rustyrepo/` | The configuration directory `conf.d` (settings and declarations) and the files it references (password files, client certificates, SSH keys, LDAP/OIDC secrets, signing key files). Also `gpg_keys` and `upload_gpg_keys` files kept elsewhere. |
| `<data_dir>/pool/` | Package and metadata files. Mirrored content can be downloaded again (slow, and upstream content may be gone); **uploaded packages exist only here**. |
| Remotes and repositories that are not declared in `conf.d` | They exist only in the database. `rustyrepo export` prints them as YAML (secrets redacted) for version control. |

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
     Your files in `/etc/rustyrepo/conf.d` are kept. If you did edit the
     packaged `00-rustyrepo.yaml`, the package manager keeps your version
     and stores the new one next to it (`.dpkg-dist` or `.rpmnew`), which
     the daemon ignores.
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
| `invalid configuration in ...` | Syntax error, unknown key or invalid value; the message names the file (or the directory) and the key. `rustyrepo config check` shows the merged result. A `content` or `admin` mapping without `listen` in any file is an error. |
| A setting has no effect | A later file in `conf.d` overrides it (`rustyrepo config check` prints the merged result and the files read); the file name does not end in `.yaml`/`.yml`; the daemon was not reloaded; or the setting needs a restart (`rustyrepo reload` prints a warning). |
| `rustyrepo reload`: `the daemon is not running (no live process in .../daemon.pid)` | The daemon is stopped, or `-c` points to a configuration with another `data_dir` than the daemon's. |
| `rustyrepo reload`: `signalling the daemon (pid N)` fails | Run it as root or as the daemon's user. |
| `rustyrepo reload`: `the daemon could not reload: ...` | The daemon kept its old settings or could not apply a declaration; the message and the daemon's log give the reason. |
| A change made in the web UI is gone after a reload | The remote or repository is declared in `conf.d`; declarations are applied again at every reload. Change the file. |
| `signing key X exists with fingerprint ..., the file has ...` | A declared key file differs from the stored key. Keys are not replaced silently: restore the right file, or `rustyrepo key delete X` first if the key is to be replaced. |
| `the key is protected by a passphrase; give it` / `the passphrase does not unlock the key` | `rustyrepo key import --passphrase-file`, or `passphrase_file` in the declaration. |
| Daemon does not start: `content listener ...` / `admin listener ...` | Port in use or not permitted. Change `listen`; ports below 1024 need `CAP_NET_BIND_SERVICE` (section 3). |
| `cannot switch to the owner (uid ...)` | The CLI ran as root and could not run `setpriv`. Run the command as the data directory's owner: `sudo -u rustyrepo rustyrepo ...`. |
| `Permission denied` on files in `/home` or `/root` | The systemd sandbox hides them. Move the files below `/etc/rustyrepo` (group `rustyrepo`, 0640). |
| Writes to a custom `data_dir` fail under systemd | Add `ReadWritePaths=` in a drop-in (section 3). |
| `another sync or publish is running; try again later` | `gc` needs exclusive access. Retry later or let the maintenance window do it. |
| `a sync is already running` | The repository is locked by another sync (CLI or daemon). Wait, or check `rustyrepo status`. |
| Sync fails: `N packages are not accessible ...` | Upstream refuses packages (missing entitlement, 404). Use `strategy: prune` with `on_inaccessible: skip`; see [vendor-repositories.md](vendor-repositories.md). |
| Sync fails: too many inaccessible packages | `max_inaccessible` was exceeded, usually expired credentials. Check with `rustyrepo remote test`; after fixing, `rustyrepo remote recheck`. |
| Signature verification of the metadata fails | `gpg_keys` does not contain the upstream signing key, or the key rotated. Update the key file. |
| `signing key X does not exist` on `apply` or reload | Create it first (`rustyrepo key generate X --uid ...`), import it (`rustyrepo key import`), or declare it under `signing_keys`. |
| `publication A of B overlaps with ...` | Publication paths must not contain each other. Choose distinct paths. |
| Clients: `repomd.xml GPG signature verification error` | For `prune`, `rebuild` and `resign`, the metadata is signed with your key: clients need `repodata/repomd.xml.key` (APT: `archive-key.asc`) as `gpgkey`/`Signed-By`. |
| Clients get 404 on a pinned publication | Pinned publications are empty until promoted: `rustyrepo publish <path> <snapshot-or-path>`. |
| Clients get 401/403 | Publication `access` rules: client address not in `allow`, or missing basic auth user. Behind a proxy, set `auth.trusted_proxies`. |
| Disk full | `rustyrepo usage`, lower `retention`, delete snapshots, `rustyrepo gc`. For rsync remotes, `staging/<remote>` holds hardlinks of the current upstream files: they share space with the pool, but a blob that is still in staging frees no space when `gc` removes it from the pool. |
| Jobs stay `queued` | `max_parallel_jobs` reached, or a `gc`/`verify` job is running (they run alone). `rustyrepo status`. |
| A job is `failed` with "interrupted (process stopped)" | The daemon was restarted during the job. Run the sync again. |
| Scheduled syncs run at the wrong hour | Cron times use the system time zone (`timedatectl`; `TZ` in containers). |
| `verify` reports corrupt or missing blobs | See [Verify](#verify); check the storage for hardware errors. |
| More detail needed | `RUSTYREPO_LOG=debug`, `rustyrepo job log <id>`. |
