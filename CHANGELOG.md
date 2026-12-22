# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The release workflow uses the
section of the tagged version as the release notes.

## [Unreleased]

## [0.2.0] - 2026-12-22

### Release monitors
- New: `monitors` watch a project for new versions of a package in a local
  repository: GitHub releases or tags, GitLab releases or tags, or a web page
  (regular expression). Versions are compared as the repository's package
  manager does. A new version is reported under *Needs attention* with a
  button for the monitor's action (`notify: true`, the default) or the action
  runs at once: download the files and publish them (upload job), start a
  GitHub Actions workflow, or start a GitLab pipeline. Configuration
  directory, `rustyrepo apply`, API and web UI (page *Monitors*); tokens are
  stored encrypted. See the administration guide, chapter 16.
- *Needs attention* entries can be acknowledged (role operator); they stay
  away until something new happens. API: `key` on each warning of
  `/api/v1/status`, `POST /api/v1/attention/ack`, `/api/v1/monitors`.
- CLI: `rustyrepo monitor list|show|delete`.
- Monitors are checked once a day (06:00) unless `schedule` says otherwise
  (before: every hour).
- The monitor form checks each field when it is left (address, regular
  expression, cron expression with the next run times, package in the
  repository) and marks it, in the fancy scheme with a green or red light.
  Pattern and API URLs are derived from the project address until *Custom*
  is ticked; a magnifier button searches the packages of the repository;
  release assets offer common patterns for the repository's format.

### Documentation
- Each guide is now a folder of chapters (`docs/<guide>/NN.Title.md`) with a
  contents page (`00.Overview.md`) and links up, back and forward in every
  chapter; `docs/README.md` lists all guides and chapters. The web UI shows
  the same chapters with buttons for up, back and forward. Addresses of
  sections from before the split (`#/docs/<guide>/<section>`) still work.

### Web UI
- Translations: the UI is available in English and German. It follows the
  language of the browser; a language chooser in the header and on the login
  page overrides it (remembered by the browser). Dates and numbers follow the
  language. The documentation stays English. Long menu entries widen the
  menu instead of wrapping.
- A link to the section that is already shown scrolls to it again (before,
  the contents at the top of a document did nothing once the address was
  that of the section).
- Fancy scheme: the selected tab is marked by its glowing light, as in the
  menu; pages no longer show through the gap above the top bar when they
  scroll under it; the headlines of the documentation page are bolted plates;
  tabs are small plates with a bolt left and right.
- The *Preview* button of the edit pages is now *Dry run*: it says that
  nothing was saved, what saving would do, and shows the configuration entry
  that would be stored.
- The buttons up, back and forward of the documentation end where the text
  does, not at the edge of the window.

### API
- Optional OpenAPI listener (`openapi.listen`): the REST API with Swagger UI
  at `/`, built into the program, and the OpenAPI document with the listener
  as its server, for trying the API in a browser. Off by default.
- The OpenAPI document is installed as `/usr/share/rustyrepo/openapi.json`
  and attached to each release.
- `GET /api/v1/repositories/{name}/packages?q=` lists the packages of the
  latest snapshot whose names contain `q`, with their newest version.
- `GET /api/v1/schedule?cron=` checks a cron expression and returns the next
  times it is due.

### Operations
- Documentation for air-gapped environments (admin guide, chapter 15):
  connections the daemon makes, offline installation, carrying repositories
  across on media; `tests/airgap/run.sh` checks that procedure.
- Dependabot keeps Cargo crates, GitHub Actions, npm packages and container
  images up to date.

### Fixed
- A failed signature check of upstream metadata says that the file does not
  match a trusted key's signature instead of an internal message
  ("assertion failed").
- Changes made in the UI or through the API no longer add a `name:` line to
  every other entry of `zz-rustyrepo-managed.yaml`.

## [0.1.0] - 2026-12-21

First release, a minimum viable product. It has not been tested extensively
yet; more iterations follow before 1.0.0. Rustyrepo replaces reposync, rsync
scripts and createrepo_c with one program: a CLI and a daemon that mirror,
filter, re-sign, rebuild and serve RPM and APT repositories.

### Repositories
- RPM (rpm-md) and APT repositories with four strategies: `mirror`
  (byte-identical, optionally re-signed), `prune` (keep only the packages we
  may and want to download, regenerate and re-sign the metadata),
  `rebuild` (metadata generated from package headers, from several remotes
  and uploads) and `hosted` (your own uploaded packages only).
- Hosted repositories keep every uploaded version of a package in the
  metadata, so clients can install or go back to an older version
  (`apt install foo=1.0-1`, `dnf downgrade foo`) until it is removed.
- Upstreams over HTTP(S) (retries, mirror failover, resume, rate limit,
  proxy, basic/bearer auth, client certificates, mirrorlist/metalink),
  rsync (two-stage fetch, hardlink ingest, password file and SSH keys) and
  `file://`.
- Vendor repositories that list packages we may not download: skip list
  with `on_inaccessible`, `recheck_inaccessible` and the `max_inaccessible`
  safeguard; inaccessible packages are pruned from primary, filelists,
  other, updateinfo and modules.
- Filters: architectures, include/exclude name globs, keep the newest N
  versions (rpmvercmp and dpkg semantics), build date ranges.
- Content-addressed pool with deduplication across repositories, snapshots
  for every change, publications that follow the latest snapshot or are
  promoted explicitly, atomic switches, old indices kept under `by-hash/`.
- Signing keys (RSA 4096 or Ed25519) sealed with the master key, or an
  external signing command for HSM/agent setups. Existing OpenPGP keys can
  be imported (`rustyrepo key import`, API, web UI, or `signing_keys` in the
  configuration), including passphrase-protected keys and keys that sign
  with a subkey, so clients keep the key they already trust.
- `rustyrepo createrepo`: offline replacement for createrepo_c with the same
  metadata (semantic diff clean on Rocky 9, EPEL 9 and openSUSE Leap 15.6)
  and an `--update` cache.
- Dependency closure report with lookaside repositories (`rustyrepo
  closure`, API and web UI), like `dnf repoclosure`.
- Disk usage report, garbage collection with dry run, pool verification
  (also scheduled weekly).

### Configuration
- The configuration is a directory of YAML files (`/etc/rustyrepo/conf.d`),
  read in the order of the file names and merged: mappings key by key,
  later files win. The packages install `00-rustyrepo.yaml`; site settings
  go into further files, one per concern (Puppet, Ansible). A single YAML or
  TOML file is accepted with `-c`.
- The files may declare remotes, repositories and signing keys (`remotes`,
  `repositories`, `signing_keys`, each a mapping by name). The daemon applies
  them at start and on reload; `rustyrepo apply` does so from the command
  line, `rustyrepo export` prints the current state as YAML.
- `rustyrepo config check` validates the files and prints the merged
  configuration; errors name the file and the key.
- `rustyrepo reload` (also `systemctl reload rustyrepo` and SIGHUP) makes
  the daemon re-read the configuration without a restart: log, authentication,
  scheduler and sync settings and the declarations. It checks the
  configuration first, leaves the daemon untouched if it is invalid, and
  exits with 0 only on success. Paths and listeners need a restart.
- Remotes and repositories that are created or changed in the web UI or
  through the API are written to the daemon's own file in the configuration
  directory (`zz-rustyrepo-managed.yaml`), whose definitions replace those
  of the other files; a reload therefore keeps them. Deleting an object that
  another file declares is refused with the name of that file.

### Daemon
- Job queue with per-repository locking, cancellation and restart recovery;
  cron schedules with missed-run policy and jitter; maintenance window.
- Content listener with Range/ETag, directory listing, per-publication IP
  allow lists and basic-auth users.
- Admin listener: REST API (`/api/v1`, OpenAPI document), live job logs
  (SSE), Prometheus metrics, health endpoints, optional TLS.
- Structured log: JSON, one object per line (or text), to standard output
  (journald, `docker logs`) or to a log file (`log.file`) that is reopened
  on reload; a logrotate configuration is included.
- Web UI for all daily operations (dashboard, repositories, remotes, skip
  reports, snapshot diffs, uploads, publications, jobs, keys, access,
  storage, dependencies).
- Three colour schemes, chosen in the UI and remembered by the browser:
  "Fancy" (default; bolted rusty metal plates), "Boring bright"
  and "Boring dark". All use the font Alte DIN 1451 Mittelschrift, which is
  part of the binary like the textures (see `NOTICE` for their licences).
- Notices for the whole session (break-glass login as root) are a bar at
  the bottom of the window.
- The documentation is part of the program: a "Documentation" menu shows
  the guides, and "?" links next to headlines open the matching chapter.
- The repository form offers only the strategies and fields that fit the
  choices made before; architectures are picked from a list or typed.
- Repositories and remotes carry the logo of the operating system they are
  for (set with `os`, otherwise guessed from names and URLs).
- Headlines show where a page belongs ("Repositories / el9", "Jobs / #13");
  the footer links to the source and credits font, texture, Rust and Claude.

### Authentication
- Roles `viewer`, `operator` and `admin` on every route; server-side
  sessions with CSRF protection; login rate limiting.
- Configurable session timeouts: `auth.session_idle` (how long a login
  lasts without a request, default 8 hours) and `auth.session_lifetime`
  (absolute, default 12 hours).
- LDAP (OpenLDAP, Samba AD, Active Directory; LDAPS/StartTLS; nested
  groups), OIDC (Authorization Code + PKCE; device login for the CLI).
- Break-glass account `root`: local password reset only, network allow
  list, optional shorter sessions (`auth.root.session_lifetime`), audited
  with an optional webhook.
- Service-account tokens with role, repository scope and expiry; personal
  tokens.

### Packaging
- Static binaries for x86_64 and aarch64 (musl, mimalloc), `.deb` and
  `.rpm` packages with a hardened systemd unit, multi-arch container image
  on ghcr.io. Artefacts are signed with Sigstore and carry build provenance.
- A Docker Compose project with Traefik as reverse proxy
  (`packaging/compose`): UI and repositories on ports 443/80, Traefik's
  dashboard on 10443. Behind a proxy named in `auth.trusted_proxies`, the
  content listener uses the forwarded client address for `access.allow`.
- TLS with rustls and aws-lc-rs (post-quantum hybrid key exchange
  X25519MLKEM768 offered first).

### Known limitations
- Not generated: sqlite metadata databases and zchunk files (dnf and zypper
  use the XML metadata).
- `xml:base` locations in upstream RPM metadata are refused.
- APT repositories are generated from uploads only (`hosted`); use `prune`
  to filter an APT upstream.
- With a single configuration file instead of a directory, changes made in
  the web UI are not written back and a reload overwrites declared objects.
- No S3 storage backend yet; no rsync serving.
