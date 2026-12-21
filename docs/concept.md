# Rustyrepo – Concept

Status: v4 (2026-12-20). Owner decisions are recorded in §7.

## 1. Purpose

Rustyrepo manages software package repositories. It replaces the usual combination of

- `reposync` / `dnf reposync`, `debmirror`, `apt-mirror` (fetching upstream repositories),
- `rsync` (mirroring trees from upstream mirrors),
- `createrepo_c` / `dpkg-scanpackages` / `reprepro` (generating repository metadata),
- an ad-hoc web server, cron jobs and shell scripts glueing all of the above together

with one self-contained tool that has a CLI, a REST API and a web UI.

It is written in Rust and licensed under the BSD 3-Clause license.

## 2. Scope

### 2.1 Supported repository formats (v1)

| Format | Distributions | Upstream metadata |
|---|---|---|
| RPM (rpm-md / yum) | RHEL clones (Rocky Linux, AlmaLinux, Oracle Linux), Fedora, EPEL, openSUSE, third-party vendor repos | `repodata/repomd.xml` + primary/filelists/other, `comps.xml`, `updateinfo.xml`, `modules.yaml`, SUSE `susedata`, optional `repomd.xml.asc` |
| Debian (APT) | Debian, Ubuntu, third-party vendor repos | `dists/<suite>/InRelease` / `Release(.gpg)`, `Packages`, `Sources`, `Contents-*`, `i18n`, `by-hash/`, `pool/` |

Target releases are those currently supported by their vendors (e.g. EL 8–10, Debian 12–13, Ubuntu 22.04–26.04). EL 8/9 modularity (`modules.yaml`) must be preserved; EL 10 no longer ships it.

### 2.2 Core features

1. **Mirroring**: synchronise multiple upstream repositories to local storage over HTTP(S), `file://` or **rsync**, incrementally and with checksum verification.
2. **Authenticated upstreams**: username/password (HTTP basic, or rsync daemon auth), bearer tokens, TLS client certificates.
3. **Partial upstreams and re-signing**: mirror repositories whose index lists packages we may not download. Inaccessible packages are pruned from the metadata, which is then **re-signed with our own key**. Re-signing is also possible without any pruning.
4. **Hosting local packages**: build repositories from uploaded or locally dropped `.rpm`/`.deb` files (the `createrepo_c` use case).
5. **Metadata generation and filtering**: filter upstream content, merge sources, generate RPM and APT metadata, and sign it.
6. **Snapshots and publications**: every sync produces an immutable snapshot. Snapshots are published under stable URLs and can be promoted (e.g. `dev` → `test` → `prod`). Publishing is atomic.
7. **Triggering**: syncs start from the built-in scheduler (cron syntax), the CLI (system cron or systemd timers), the REST API or the web UI.
8. **Serving**: a built-in HTTP server serves published repositories. The published trees are plain directories, so nginx or Apache can serve them as well.
9. **Logging**: each job has its own log, viewable live in the web UI. There is also an application log and an audit log.
10. **Web UI and API**: authentication via **LDAP and OIDC**, plus a local break-glass account `root`.

### 2.3 Non-goals for v1

- Multi-node clustering or HA (single node, single SQLite database)
- Object storage (S3) backends. Planned for a later version, so the storage layer is abstracted from the start (§4.1).
- Serving repositories via rsync to downstream mirrors
- Vendor entitlement systems (Red Hat CDN, SUSE SCC). Generic auth (§2.2) is supported.
- Other formats (Alpine, Arch, Python, containers, …)
- Re-signing *packages*. Only repository metadata is signed.

## 3. Concepts / domain model

```
Remote ──feeds──► Repository ──sync/upload──► Snapshot (immutable) ◄──points to── Publication (URL path)
```

- **Remote**: an upstream source. It has a type (`rpm`/`deb`), a transport (`https://`, `http://`, `file://`, `rsync://`, rsync over SSH), credentials, a TLS client certificate, a proxy, and trusted OpenPGP keys. For APT it also lists suites, components and architectures. A remote can feed several repositories.
- **Repository**: a managed package set. Its source is one or more remotes, uploads, or both. Its **metadata strategy** is one of:

  | Strategy | Metadata | Signature | Filters | Missing packages | Typical use |
  |---|---|---|---|---|---|
  | `mirror` | upstream, byte-identical | upstream (or re-signed with `resign: true`) | no | sync fails | distribution mirrors |
  | `prune` | upstream, with entries for removed packages cut out | ours | yes | may be skipped (§4.5) | filtered mirrors, **partial-access vendor repos** |
  | `rebuild` | generated from package headers | ours | yes | n/a | uploads, merging several sources |

  `prune` keeps every field the vendor wrote. It only drops whole package entries and fixes the checksums that depend on them. It needs no package headers, so it is fast and reproduces the vendor's metadata faithfully.
- **Filters** (`prune`/`rebuild`): architecture; name include/exclude (glob/regex); keep the newest N versions; newer/older than a date; for RPM, also by advisory.
- **Snapshot**: an immutable manifest (path → content hash) created by each sync or upload that changed something. It records which packages were skipped and why.
- **Publication**: a named URL path that points to a snapshot. It either follows the newest snapshot automatically or is pinned and moved by promotion.
- **Job**: one execution of sync, publish, GC, etc. It has a state, statistics and a log.

## 4. Key design decisions

### 4.1 Content-addressed storage

All files are stored once in a pool keyed by SHA-256: `<data_dir>/pool/sha256/ab/cdef…`. Upstream checksums (possibly SHA-1/MD5) are verified on download; SHA-256 is always computed locally.

- Deduplication across repositories, snapshots and point releases
- **Import** of existing reposync/rsync trees without re-downloading
- Garbage collection of blobs no snapshot references
- All pool access goes through a `BlobStore` trait (local filesystem in v1, S3 later). Publication trees stay local in v1.

### 4.2 Atomic publication

A publication is materialised as a **hardlink tree** to pool blobs (fallback: reflink, then copy). The live path is a symlink, and switching it is a single atomic `rename()`. Clients never see half-updated repositories, and external web servers can serve `<data_dir>/public` directly.

Clients that are in the middle of an update during a switch keep working:
- **APT**: publish `by-hash/` and keep the previous snapshot's index files in it.
- **RPM**: keep the previous snapshot's checksum-named `repodata/*` files for a grace period.

Only publications are materialised; snapshots are DB manifests. This keeps link counts well below the ext4 limit of 65 000 per inode. XFS is recommended for large installations.

### 4.3 Upstream transports

All transports implement one `Transport` trait: fetch a named file, or fetch a list of files into the pool. The format logic (what to fetch, how to verify it) is shared.

**HTTP(S)** (built in, `reqwest` + rustls)
- Concurrent downloads, resume via Range, retry with backoff, mirror failover, metalink/mirrorlist, proxy, bandwidth limit, conditional GET
- Auth: basic (username/password), bearer token, TLS client certificate

**rsync** (runs the system `rsync` binary as a subprocess)

The rsync protocol is not re-implemented. The external `rsync` program is used, which also keeps the GPL-licensed tool outside our binary. Supported sources are `rsync://host/module/path` (with daemon auth via `--password-file`) and `user@host:path` over SSH (with a key file).

Each remote has a persistent **staging directory** on the same filesystem as the pool, so rsync's quick check and delta transfer work across runs. A sync runs in two stages:
1. rsync only the top-level metadata (`repodata/`, or `dists/<suite>/…`) into a temporary directory. Parse it and verify signatures.
2. Compute the needed files (after filters), and rsync exactly those with `--files-from`.

Afterwards Rustyrepo verifies the checksums against the metadata and **hardlinks** staging files into the pool, so no data is copied. rsync replaces files via temp file and rename, so pool blobs are never modified. `--inplace` and `--append` are therefore forbidden.

If the upstream changed between the two stages (a missing or mismatching file), the sync retries. If it still fails, the job fails and the previous snapshot stays live.

`rsync` is a runtime dependency only for rsync remotes. It is listed as `Recommends` in our `.rpm`/`.deb` packages and included in the container image.

**file://** reads a local tree, for example an NFS mount.

### 4.4 Sync algorithm (outline)

1. Fetch the top-level metadata (`repomd.xml` / `InRelease`).
2. Verify its OpenPGP signature if keys are configured. Reject on failure.
3. If it is unchanged since the last snapshot (and no skipped packages are due for a recheck), finish with no change.
4. Fetch the referenced metadata files and verify their checksums.
5. Parse the package lists and apply filters.
6. Fetch the packages missing from the pool and verify size and checksum. Classify failures (§4.5).
7. Produce the metadata according to the strategy (verbatim / pruned / generated) and sign it if needed.
8. Store the snapshot manifest, including the skip report. Update the auto-following publications atomically.

### 4.5 Partial upstreams, pruning and re-signing

This covers vendor repositories whose index lists packages the account may not download.

**Failure classification per package download**

| Response | Meaning | Handling |
|---|---|---|
| 401, 403, 404, 410 (HTTP) / "No such file" or permission denied (rsync) | not accessible to us | **skip** if the remote has `on_inaccessible: skip`, otherwise fail |
| 5xx, timeout, connection reset, checksum mismatch | transient or broken | retry with backoff; if it still fails, the job fails (never skipped silently) |

**Skip list.** Inaccessible packages are recorded per remote (package, HTTP status, first seen, last checked). On later syncs they are not requested again until `recheck_inaccessible` has passed (default 7 days). This avoids thousands of failing requests per run and keeps logs readable. The UI and the job summary show skipped packages, and a forced recheck is possible.

**Safeguards**
- `max_inaccessible`: an absolute number or percentage. If more packages are inaccessible, the sync fails. This catches expired credentials, which would otherwise prune the whole repository.
- If a package that was previously accessible becomes inaccessible, the job is marked as a warning.
- An optional dependency-closure check (`repoclosure`-like) reports, but does not block, packages whose dependencies were pruned away.

**Pruning metadata**
- **RPM**: stream `primary`, `filelists` and `other` and drop the `<package>` elements of removed packages. The `pkgid` checksum links the three files. Also drop affected entries from `updateinfo.xml` (package lists, and whole advisories that end up empty) and from `modules.yaml` (artifact lists). Pass the remaining metadata through unchanged, recompress, and write a new `repomd.xml` with new checksums, sizes and open-checksums. Sign it as `repomd.xml.asc`.
- **APT**: drop stanzas from `Packages` (and `Sources` if mirrored); leave out `Contents`, `dep11` and `cnf`, which describe every upstream package. Recompress, write a new `Release` with new hashes and `Acquire-By-Hash`, and sign it as `InRelease` and `Release.gpg`.
- Package files and their own signatures stay untouched. Clients keep `gpgcheck=1` against the vendor's package key and trust **our** key for the repository metadata (`repo_gpgcheck`, or `signed-by=` for APT).

**Re-signing only** (`mirror` + `resign: true`): keep the metadata byte-identical and replace the signature. For RPM, sign `repomd.xml` again. For APT, re-sign the unchanged `Release` into new `InRelease`/`Release.gpg`. This is useful for upstreams that are unsigned, or signed with keys that clients should not have to trust.

### 4.6 Metadata generation (createrepo_c / APT replacement)

- **RPM**: read RPM headers in pure Rust and generate `primary`, `filelists`, `other` (gz/xz/zstd), `repomd.xml` and optionally the sqlite databases. Merge `comps`, `updateinfo` and `modules.yaml`. Support incremental generation. A standalone `rustyrepo createrepo <dir>` command makes the tool a drop-in for existing scripts.
- **APT**: read `control` from `.deb` files and generate `Packages`, `Sources` (optional), `Release`, `InRelease`/`Release.gpg` and `by-hash/`.
- Compatibility is checked against `dnf`, `zypper` and `apt` in containers. Output must be semantically equivalent to `createrepo_c`/`apt-ftparchive` output.

### 4.7 Signing keys

- Rustyrepo manages OpenPGP signing keys: generate, import, export the public key, rotate. A key is assigned per repository.
- Private keys are stored encrypted with a master key, held in a file outside the DB (e.g. `/etc/rustyrepo/master.key`).
- Optionally an external signing command can be used instead (`gpg`, HSM wrapper).
- Each repository signed by Rustyrepo includes its public key at a well-known path: `repodata/repomd.xml.key` (RPM, where dnf and zypper look for it) and `archive-key.asc` (APT, armored, usable with `Signed-By:`).
- Key rotation: clients first trust the new key next to the old one, then the repository switches its `signing_key` (one signature at a time; see docs/vendor-repositories.md).

### 4.8 Process architecture

A single binary `rustyrepo`:

- `rustyrepo serve` – the daemon: job runner, scheduler, REST API, web UI and content server.
- `rustyrepo <command>` – the CLI. Management commands use the daemon's API. Offline commands (`createrepo`, `import`, `verify`, `root reset-password`) work locally.

The daemon has two listeners:

| Listener | Default | Serves | Auth |
|---|---|---|---|
| content | `0.0.0.0:8080` | published repositories (GET/HEAD, Range) | none (optional basic auth or IP allowlist per publication) |
| admin | `127.0.0.1:8081` | web UI, REST API, metrics, SSE log streams | required (§4.11) |

Both can use TLS (rustls) or run behind a reverse proxy.

### 4.9 Configuration and state

- The daemon settings (listeners, data dir, DB path, logging, LDAP/OIDC settings, master key path) live in a directory of YAML files, `/etc/rustyrepo/conf.d`. The files are read in the order of their names and merged (mappings key by key, later files win), which suits configuration management such as Puppet. `rustyrepo reload` makes the running daemon re-read them; listeners and paths need a restart.
- Remotes, repositories, publications and schedules live in **SQLite** (WAL mode), edited via the UI, API or CLI.
- A declarative workflow is supported: the same YAML files may declare remotes, repositories and signing keys, which the daemon applies at start and on reload (idempotent; nothing is deleted). `rustyrepo apply` does the same from the command line (with `--dry-run` showing a diff), and `rustyrepo export` prints the current state in that form.
- Inline secrets (upstream passwords and tokens, local signing keys) are encrypted with the master key. Credentials given as files (`password_file`, `token_file`, SSH and TLS client keys) stay files on the host. Secrets are write-only in the UI/API and never logged.

### 4.10 Jobs, scheduling and logging

- A job queue in the DB allows at most one running job per repository and has a global concurrency limit. Jobs can be cancelled. Interrupted jobs are marked failed on restart.
- Per-repository cron schedules. External cron can call `rustyrepo sync <repo>` instead.
- `tracing`-based logging. The application log is structured JSON, one object per line (or text), and goes to stdout/journald or to a log file that is reopened on reload (logrotate). Per-job logs go to `<data_dir>/logs/jobs/<id>.log`, streamed to the UI via SSE. The audit log is stored in the DB.
- Prometheus `/metrics`, `/healthz`, `/readyz`.

### 4.11 Authentication and authorisation

**Identity sources (v1)**

| Source | Use | Notes |
|---|---|---|
| **OIDC** | interactive UI login (SSO) | Authorization Code flow with PKCE. Roles are mapped from a configurable claim (e.g. `groups`). Works with Keycloak, Entra ID, Authentik, Dex, … |
| **LDAP** | UI login with username/password; CLI login | LDAPS or StartTLS. Bind with a service account, then search for the user, then bind as the user. Roles are mapped from group membership (`memberOf`, or a group search for POSIX/389ds/AD nested groups). |
| **Local `root`** | break-glass only | see below |
| **Service accounts** | automation (CI, cron on other hosts) | local, non-interactive, API tokens only |

**Roles**: `admin` (everything), `operator` (trigger syncs, promote, upload, cancel jobs), `viewer` (read-only). Users have no stored role; the role is re-evaluated from LDAP groups or OIDC claims at each login.

**API tokens**: personal tokens for LDAP/OIDC users always have an expiry. They are checked again against LDAP on use (cached for a few minutes). OIDC-user tokens are revoked when the user is no longer allowed at their next login, and admins can revoke them manually. Service-account tokens can be long-lived and are scoped to a role and optionally to specific repositories.

**Break-glass account `root`**
- Always exists and always has the `admin` role. It works when LDAP and OIDC are unreachable or misconfigured, which is its purpose.
- Its password (argon2id) is set during `rustyrepo init`. It can only be reset on the host with `rustyrepo root reset-password`, which needs filesystem access to the DB. It cannot be changed via the API by anyone else.
- It is allowed only from configurable source networks (`auth.root.allow`, default: loopback). It cannot own API tokens. Its session lifetime can be set separately (shorter) from that of other users.
- Every root login (successful or failed) is written to the audit log at `WARN` level and shown as a bar at the bottom of the UI. A webhook can be sent if configured.
- Login is rate-limited, with lockout backoff. This applies to all password logins.

**Sessions**: server-side sessions with secure, HttpOnly, SameSite cookies, and CSRF protection on all state-changing UI requests. A session ends after a configurable idle time (default 8 hours) and at the latest after a configurable absolute lifetime (default 12 hours).

### 4.12 Licensing constraints

- The project is BSD-3-Clause and ships as a statically linked binary. It links no GPL code (no `librpm`, `libcreaterepo_c`, `libapt`). Formats are implemented from their specifications.
- `rsync` and an optional external `gpg` run as separate programs, not linked. The container image contains GPL programs (rsync), so its documentation must point to their sources.
- `cargo-deny` enforces the licence allowlist in CI.

### 4.13 Distribution

| Artefact | Build | Notes |
|---|---|---|
| Static binary | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | tarball with example config and systemd unit |
| `.rpm` | `cargo-generate-rpm` | EL 8–10; systemd unit, `rustyrepo` system user, `/etc/rustyrepo`, `/var/lib/rustyrepo`; `Recommends: rsync` |
| `.deb` | `cargo-deb` | Debian 12–13, Ubuntu LTS; same layout |
| Container image | multi-stage build on a minimal base that includes `rsync` and `openssh-client` | runs as a non-root user; data in a volume; OCI labels |

Release artefacts are signed. The project's own packages are published with Rustyrepo itself.

## 5. Example configuration

```yaml
# /etc/rustyrepo/conf.d/60-repos.yaml – applied by the daemon at start and on
# `rustyrepo reload`, or with `rustyrepo apply`

remotes:
  rocky9-baseos:
    type: rpm
    url: rsync://rsync.example-mirror.org/rocky/9/BaseOS/x86_64/os/
    gpg_keys: [/etc/rustyrepo/keys/RPM-GPG-KEY-Rocky-9]

  debian-trixie:
    type: deb
    url: https://deb.debian.org/debian
    suites: [trixie, trixie-updates]
    components: [main, contrib]
    architectures: [amd64]
    gpg_keys: [/usr/share/keyrings/debian-archive-keyring.gpg]

  vendor-x:
    type: rpm
    url: https://repo.vendor-x.example/el9/
    auth:
      type: basic
      username: acme
      password_file: /etc/rustyrepo/secrets/vendor-x
    gpg_keys: [/etc/rustyrepo/keys/vendor-x.asc]
    on_inaccessible: skip
    recheck_inaccessible: 7d
    max_inaccessible: "60%"

repositories:
  rocky9-baseos:
    remotes: [rocky9-baseos]
    strategy: mirror
    schedule: "0 3 * * *"
    retention:
      snapshots: 14
    publications:
      - path: rocky/9/BaseOS/x86_64/os
        follow: latest
      - path: rocky/9/BaseOS/x86_64/prod

  vendor-x-el9:
    remotes: [vendor-x]
    strategy: prune               # drop what we can't download, re-sign
    signing_key: rustyrepo-2027
    schedule: "30 2 * * *"
    publications:
      - path: vendor-x/el9
        follow: latest

  internal-el9:
    type: rpm
    strategy: rebuild
    sources: [upload]
    signing_key: rustyrepo-2027
    filters:
      keep_newest: 5
    publications:
      - path: internal/el9
        follow: latest
```

## 6. Open questions

None at the moment. All questions are answered in the decision log (D8–D11).

## 7. Decision log

| # | Date | Decision |
|---|---|---|
| D1 | 2026-12-20 | Uploads and local package hosting are in v1. |
| D2 | 2026-12-20 | S3/object storage comes later. Keep the `BlobStore` abstraction from the start. |
| D3 | 2026-12-20 | LDAP and OIDC are in v1, plus a local break-glass account `root`. |
| D4 | 2026-12-20 | Fetching upstreams via rsync is supported. Serving via rsync is not. |
| D5 | 2026-12-20 | Red Hat CDN and SUSE SCC are out of scope. Username/password auth for a commercial third-party repo is required. |
| D6 | 2026-12-20 | Distribution as a static binary, `.rpm`, `.deb` and a container image. |
| D7 | 2026-12-20 | Repositories can be re-signed. Partial-access upstreams are pruned to their downloadable packages and re-signed. |
| D8 | 2026-12-20 | The commercial vendor repository is **RPM**, so RPM `prune` comes first (phase 2). |
| D9 | 2026-12-20 | The vendor signs its repository metadata (`repomd.xml.asc`). It is verified against the vendor key before pruning and re-signing. |
| D10 | 2026-12-20 | Directories to support: **Samba AD, Windows AD, OpenLDAP**. Nested AD groups use `LDAP_MATCHING_RULE_IN_CHAIN` (1.2.840.113556.1.4.1941); OpenLDAP uses `memberOf` (overlay) or a group search (`groupOfNames`/`groupOfUniqueNames`/`posixGroup`). The OIDC provider is open; tests use Keycloak. |
| D11 | 2026-12-20 | Forge: **GitHub** (GitHub Actions CI). Container registry: **ghcr.io**. |
