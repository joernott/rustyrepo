# Rustyrepo

Rustyrepo mirrors, filters, re-signs and serves **RPM** and **APT**
repositories. It replaces `reposync`, `rsync` scripts and `createrepo_c` with
one tool that has a CLI, a REST API and a web UI.

> Status: 0.1.0, the first MVP release. It has not been tested extensively
> yet; expect changes before 1.0.0. See [CHANGELOG.md](CHANGELOG.md).

## Features

- Mirror upstream repositories over HTTP(S), rsync or `file://`, with authentication
- Every sync is an immutable snapshot; publication switches are atomic
- **Prune and re-sign** vendor repositories that list packages you may not download
- Filter repositories (architecture, names, newest N versions, build dates) and sign the result
- Combine several upstreams and your own uploads into one repository (`rebuild`)
- Host your own packages; `rustyrepo createrepo` replaces `createrepo_c`
- Dependency closure checks with lookaside repositories (like `dnf repoclosure`)
- Scheduler, REST API, web UI with live job logs, Prometheus metrics
- Login via LDAP (Active Directory, Samba AD, OpenLDAP), OIDC, and a break-glass `root` account

## Documentation

- [Administration guide](docs/admin-guide.md): installation, configuration reference, operations, backup
- [Vendor repositories](docs/vendor-repositories.md): prune and re-sign a third-party repository, client configuration
- [Authentication](docs/auth.md): LDAP, OIDC, roles, tokens, the `root` account
- [Migration](docs/migration.md) from reposync, createrepo_c, debmirror and rsync scripts
- [REST API](docs/api.md)
- [Security notes](docs/security.md)
- Design: [concept](docs/concept.md), [implementation plan](docs/implementation-plan.md)

## Building

```sh
cargo build --release
# static binary
rustup target add x86_64-unknown-linux-musl
sudo apt-get install musl-tools
cargo build --release --target x86_64-unknown-linux-musl
```

## Quick start

```sh
cp packaging/rustyrepo.toml /etc/rustyrepo/rustyrepo.toml   # adjust data_dir
rustyrepo init
rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
rustyrepo apply -f repos.toml
rustyrepo sync --all
```

`repos.toml` describes remotes and repositories:

```toml
# A vendor repository that lists packages we may not download.
[[remote]]
name = "vendor"
type = "rpm"
url = "https://repo.vendor.example/el9/x86_64/"
gpg_keys = ["/etc/pki/rpm-gpg/RPM-GPG-KEY-vendor"]     # verify repomd.xml
auth = { type = "basic", username = "acme", password_file = "/etc/rustyrepo/vendor.pw" }
on_inaccessible = "skip"        # leave out packages that return 401/403/404
max_inaccessible = "60%"        # but fail if more than that is missing

[[repository]]
name = "vendor-el9"
remotes = ["vendor"]
strategy = "prune"              # keep what we can download, sign with our key
signing_key = "repo"
filters = { architectures = ["x86_64"], keep_newest = 3 }
publications = [{ path = "vendor/el9", follow = "latest" }, { path = "vendor/el9-prod" }]

# Our own packages.
[[repository]]
name = "internal"
type = "rpm"
strategy = "rebuild"
sources = ["upload"]
signing_key = "repo"
publications = [{ path = "internal/el9", follow = "latest" }]
```

```sh
rustyrepo upload internal ./build/*.rpm
rustyrepo remote skips vendor            # packages left out, and why
rustyrepo publish vendor/el9-prod vendor/el9   # promote a tested snapshot
rustyrepo createrepo /srv/repo --update  # drop-in for createrepo_c
```

Clients verify the metadata with our key (`repodata/repomd.xml.key` in every
publication) and the packages with the vendor's key:

```ini
[vendor]
baseurl=https://mirror.example.com/vendor/el9/
repo_gpgcheck=1
gpgcheck=1
gpgkey=https://mirror.example.com/vendor/el9/repodata/repomd.xml.key
       file:///etc/pki/rpm-gpg/RPM-GPG-KEY-vendor
```

### APT repositories

```toml
[[remote]]
name = "debian"
type = "deb"
url = "https://deb.debian.org/debian/"     # or rsync://ftp.de.debian.org/debian/
suites = ["trixie", "trixie-updates"]
components = ["main"]
architectures = ["amd64"]
gpg_keys = ["/usr/share/keyrings/debian-archive-keyring.gpg"]

[[repository]]
name = "debian"
remotes = ["debian"]                       # strategy "mirror": upstream files unchanged
publications = [{ path = "debian", follow = "latest" }]

# Our own .deb packages; apt.suite/component/architectures describe the result.
[[repository]]
name = "internal-deb"
type = "deb"
strategy = "rebuild"
sources = ["upload"]
signing_key = "repo"
apt = { suite = "stable", component = "main", architectures = ["amd64", "arm64"] }
publications = [{ path = "internal/deb", follow = "latest" }]
```

`prune`, `resign` and filters work as for RPM. Re-signed and generated
repositories contain our public key as `archive-key.asc`:

```
Types: deb
URIs: https://mirror.example.com/internal/deb/
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/rustyrepo.asc
```

## Daemon

`rustyrepo serve` (the systemd unit `rustyrepo.service`) runs the scheduler,
the job queue and two listeners:

- **content** (`[content] listen`, default `0.0.0.0:8080`): the published
  repositories with Range, ETag and conditional requests and an optional
  directory listing. A publication can be limited to client networks and to
  content users (HTTP basic auth):

  ```toml
  publications = [{ path = "vendor/el9", follow = "latest",
                    access = { allow = ["10.0.0.0/8"], users = ["build"] } }]
  ```
  `rustyrepo content-user set build` sets the password.
- **admin** (`[admin] listen`, default `127.0.0.1:8081`): the [web UI](#web-ui)
  at `/ui/`, the REST API under `/api/v1` (OpenAPI document at
  `/api/v1/openapi.json`), job logs as server-sent events, `/metrics`
  (Prometheus), `/healthz` and `/readyz`. See [Login and roles](#login-and-roles).

  ```sh
  export RUSTYREPO_SERVER=https://rustyrepo.example.com
  rustyrepo login                          # LDAP password, or --oidc
  rustyrepo status                         # now goes through the API
  rustyrepo sync --no-wait vendor-el9      # prints the job id
  rustyrepo job log --follow 42
  ```

Repositories with a `schedule = "0 3 * * *"` (cron syntax, local time) are
synced by the scheduler; `[scheduler]` sets the missed-run policy, jitter and
the maintenance window (garbage collection, log retention). Jobs run one per
repository and at most `[sync] max_parallel_jobs` at once; a restart marks
interrupted jobs as failed and leaves published snapshots untouched.

## Web UI

Open the admin listener in a browser (`http://127.0.0.1:8081/` by default, or
your reverse proxy) and log in with LDAP, OIDC or – from an allowed network –
as root. The UI covers the daily work:

- **Dashboard**: repositories with the last job and snapshot, running jobs,
  disk space, and what needs attention (failed syncs, packages that recently
  became inaccessible, low disk space, break-glass logins).
- **Remotes** and **repositories**: create, edit (secrets are write-only:
  leave the field empty to keep the stored one), delete, test the connection
  with the remote's credentials, sync now. The *skip report* of a remote lists
  the packages upstream refuses, with a forced recheck.
- **Snapshots**: list, compare two snapshots (packages added, updated,
  removed, skipped), delete; **publications**: promote a snapshot to a pinned
  publication.
- **Uploads** for `rebuild` repositories (drag and drop) and package removal.
- **Jobs**: filter, live log, cancel. **Signing keys**: generate, download the
  public key. **Access** (admins): service tokens, content users, sessions;
  **audit log** with filters. Users of LDAP and OIDC create personal tokens
  under *My account*.

The UI has three colour schemes, chosen in the header or on the login page
and remembered by the browser: **Fancy** (the default: rusty metal plates),
**Boring bright** and **Boring dark** (plain, in the same browns). Notices
that concern the whole session, such as the break-glass login as root, are
shown in a bar at the bottom of the window.

The UI is a set of static files in the binary that uses the REST API with the
session cookie, so it can do exactly what the API allows for your role. It
loads nothing from other servers (strict Content-Security-Policy); the font
and the textures are part of the binary. The same
operations exist in the CLI, for example `rustyrepo remote test vendor` and
`rustyrepo snapshot diff 42`.

## Login and roles

Every API route needs a role: **viewer** (read everything except tokens and
the audit log), **operator** (also sync, upload, promote, cancel jobs, gc) or
**admin** (everything). Identities (`[auth]` in `rustyrepo.toml`, see
[packaging/rustyrepo.toml](packaging/rustyrepo.toml)):

- **LDAP**: Active Directory, Samba AD (nested groups) and OpenLDAP
  (`memberOf` or a group search), LDAPS or StartTLS. Roles come from group
  membership and are checked again at every login; personal tokens are
  re-checked against the directory (cached for `cache`, default 5 min).
- **OIDC** (Keycloak, Entra ID, Authentik, Dex, …): browser login with PKCE;
  `rustyrepo login --oidc` uses the device flow. Roles come from a claim
  (`roles_claim`, default `groups`). A user who lost all mapped groups loses
  sessions and tokens at the next login attempt.
- **root**: the break-glass account. It works when LDAP and the identity
  provider are down, only from `auth.root.allow` (default: loopback), with
  15-minute sessions and no tokens; every attempt is logged at WARN level and
  can trigger a webhook. Set the password on the server:
  `rustyrepo root reset-password` (as root is fine: local commands switch to
  the owner of the data directory).
- **Service accounts**: `rustyrepo token create ci --role operator --repo
  vendor-el9 [--expires 90d]` – tokens can be limited to repositories.

```sh
rustyrepo login -u alice                 # stores a personal token for --server
rustyrepo logout
rustyrepo session list                   # web sessions; `session end ldap:bob`
rustyrepo auth test-ldap alice --password  # check the LDAP settings
```

Browser sessions use `HttpOnly`, `SameSite=Lax`, `Secure` cookies; changing
requests also need the `X-CSRF-Token` header. Failed password logins lock the
user and the source address with a doubling delay. Behind a reverse proxy set
`trusted_proxies`, so that root's network check sees the client address.

## Packages

Releases on GitHub provide a static binary (x86_64, aarch64), `.deb`
(Debian 12/13, Ubuntu 22.04/24.04), `.rpm` (EL 8–10) and a multi-arch image
`ghcr.io/OWNER/rustyrepo`. All artefacts are signed with Sigstore and carry
build provenance (`gh attestation verify <file> --repo OWNER/rustyrepo`).

The packages create the `rustyrepo` user, `/var/lib/rustyrepo`, the
configuration in `/etc/rustyrepo/` and the master key (readable by root and
the `rustyrepo` group only); start with `systemctl enable --now rustyrepo`.
Purging the `.deb` removes `/etc/rustyrepo` including the master key but keeps
`/var/lib/rustyrepo`.

```sh
docker run -d --name rustyrepo -p 8080:8080 -p 127.0.0.1:8081:8081 \
    -v rustyrepo-data:/var/lib/rustyrepo ghcr.io/OWNER/rustyrepo
docker exec -i rustyrepo rustyrepo root reset-password    # or RUSTYREPO_ROOT_PASSWORD_FILE
docker exec rustyrepo rustyrepo token create ci --role operator
```

In the image the master key lives in the volume (`secrets/master.key`); back
the volume up. Build everything locally with `packaging/build-packages.sh` and
test install/upgrade/remove on all distributions with
`packaging/test-packages.sh`.

## Licence

BSD 3-Clause, see [LICENSE](LICENSE).

The font and the rust textures of the web UI have their own licences (SIL
Open Font License 1.1; Magnific free licence with attribution: "designed by
ArthurHidden - Magnific.com"). See [NOTICE](NOTICE) and
[crates/rr-web/ui/assets/README.md](crates/rr-web/ui/assets/README.md).
