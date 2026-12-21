# Changelog

All notable changes are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/). The release workflow uses the
section of the tagged version as the release notes.

## [0.1.0] - unreleased

First release, a minimum viable product. It has not been tested extensively
yet; more iterations follow before 1.0.0. Rustyrepo replaces reposync, rsync
scripts and createrepo_c with one program: a CLI and a daemon that mirror,
filter, re-sign, rebuild and serve RPM and APT repositories.

### Repositories
- RPM (rpm-md) and APT repositories with three strategies: `mirror`
  (byte-identical, optionally re-signed), `prune` (keep only the packages we
  may and want to download, regenerate and re-sign the metadata) and
  `rebuild` (metadata generated from package headers, from several remotes
  and uploads).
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
  external signing command for HSM/agent setups.
- `rustyrepo createrepo`: offline replacement for createrepo_c with the same
  metadata (semantic diff clean on Rocky 9, EPEL 9 and openSUSE Leap 15.6)
  and an `--update` cache.
- Dependency closure report with lookaside repositories (`rustyrepo
  closure`, API and web UI), like `dnf repoclosure`.
- Disk usage report, garbage collection with dry run, pool verification
  (also scheduled weekly).

### Daemon
- Job queue with per-repository locking, cancellation and restart recovery;
  cron schedules with missed-run policy and jitter; maintenance window.
- Content listener with Range/ETag, directory listing, per-publication IP
  allow lists and basic-auth users.
- Admin listener: REST API (`/api/v1`, OpenAPI document), live job logs
  (SSE), Prometheus metrics, health endpoints, optional TLS.
- Web UI for all daily operations (dashboard, repositories, remotes, skip
  reports, snapshot diffs, uploads, publications, jobs, keys, access,
  storage, dependencies).
- Three colour schemes, chosen in the UI and remembered by the browser:
  "Fancy" (default; rusty metal plates, bolts and welds), "Boring bright"
  and "Boring dark". All use the font Alte DIN 1451 Mittelschrift, which is
  part of the binary like the textures (see `NOTICE` for their licences).
- Notices for the whole session (break-glass login as root) are a bar at
  the bottom of the window.

### Authentication
- Roles `viewer`, `operator` and `admin` on every route; server-side
  sessions with CSRF protection; login rate limiting.
- LDAP (OpenLDAP, Samba AD, Active Directory; LDAPS/StartTLS; nested
  groups), OIDC (Authorization Code + PKCE; device login for the CLI).
- Break-glass account `root`: local password reset only, network allow
  list, short sessions, audited with an optional webhook.
- Service-account tokens with role, repository scope and expiry; personal
  tokens.

### Packaging
- Static binaries for x86_64 and aarch64 (musl, mimalloc), `.deb` and
  `.rpm` packages with a hardened systemd unit, multi-arch container image
  on ghcr.io. Artefacts are signed with Sigstore and carry build provenance.
- TLS with rustls and aws-lc-rs (post-quantum hybrid key exchange
  X25519MLKEM768 offered first).

### Known limitations
- Not generated: sqlite metadata databases and zchunk files (dnf and zypper
  use the XML metadata).
- `xml:base` locations in upstream RPM metadata are refused.
- APT `rebuild` works from uploads only; use `prune` to filter an APT
  upstream.
- No S3 storage backend yet; no rsync serving.
