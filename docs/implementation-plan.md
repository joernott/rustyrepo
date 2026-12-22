# Rustyrepo – Implementation Plan

Based on [concept.md](concept.md) v4, including decisions D1–D11. Each phase ends in something usable and is tested before the next phase starts.

The order follows the project goal: first replace `reposync`/`rsync` + `createrepo_c` on the command line, including the partial-access vendor repository. Then add the daemon, authentication and UI on top of a proven engine.

## Overview

| Phase | Result | Replaces / delivers |
|---|---|---|
| 0 | Project skeleton, CI, storage, DB, logging, static binary build | – |
| 1 | CLI mirror of RPM repos over HTTP(S), rsync and file://, with auth; atomic publish; GC | `reposync`, `rsync` scripts |
| 2 | RPM `prune` + re-signing, `rebuild`, filters, `createrepo` command, CLI uploads | `createrepo_c`; **the vendor repo** (if it is RPM) |
| 3 | APT: mirror, prune/re-sign, rebuild, uploads | `debmirror`, `apt-mirror`, `reprepro` (partly) |
| 4 | Daemon: job runner, scheduler, REST API, content server; `.rpm`/`.deb`/container packaging | cron + scripts + web server |
| 5 | Authentication: OIDC, LDAP, break-glass `root`, service accounts, tokens | – |
| 6 | Web UI with live logs, skip reports, uploads | – |
| 7 | Hardening, performance, docs, release 0.1.0 (MVP) | – |
| 8 | Configuration directory (YAML, merged), reload, structured logging, session timeouts, import of signing keys | configuration management (Puppet) |

The vendor repository is RPM and signs its metadata (D8, D9), so phase 2 delivers it end to end: verify the vendor signature, prune, re-sign.

## Workspace layout

```
rustyrepo/
├── Cargo.toml                 # workspace
├── crates/
│   ├── rr-core/               # domain model, errors, config types, checksum utils, secrets (master key)
│   ├── rr-store/              # BlobStore trait + local FS impl, tree materialisation, GC
│   ├── rr-db/                 # SQLite schema, migrations (sqlx)
│   ├── rr-fetch/              # Transport trait; HTTP(S), rsync (subprocess), file:// impls
│   ├── rr-pgp/                # OpenPGP verify/sign (rPGP), key management, external signer
│   ├── rr-rpm/                # rpm-md parse / prune / generate, RPM header reading, rpmvercmp
│   ├── rr-deb/                # deb822 parse / prune / generate, .deb control reading, dpkg vercmp
│   ├── rr-sync/               # sync engine: format-agnostic pipeline, skip list, safeguards
│   ├── rr-jobs/               # job queue, scheduler, per-job log capture
│   ├── rr-auth/               # OIDC, LDAP, local root/service accounts, sessions, tokens, RBAC
│   ├── rr-web/                # axum: content server, REST API, UI (static files, uses the API), SSE
│   ├── rr-testkit/            # test-only: fault-injecting HTTP server, rsync daemon, fixtures
│   └── rustyrepo/             # binary: CLI (clap) + `serve`
├── packaging/                 # rpm/deb metadata, systemd unit, Containerfile
├── tests/                     # integration tests, fixture repos, fault-injecting test servers
├── compat/                    # container-based client tests (dnf, zypper, apt), LDAP/OIDC test stack
└── docs/
```

Core traits (sketch):

```rust
trait Transport {                       // HTTP(S), rsync, file://
    async fn fetch(&self, path: &str, dest: &mut dyn BlobSink) -> Result<FetchOutcome>;
    async fn fetch_many(&self, files: &[FileRef], store: &dyn BlobStore, prog: &Progress)
        -> Result<Vec<(FileRef, FetchOutcome)>>;   // Ok(blob) | Inaccessible(reason) | Failed(err)
}

trait RepoFormat {                      // rpm, deb
    async fn fetch_index(&self, t: &dyn Transport, prev: Option<&Snapshot>) -> Result<IndexState>;
    fn packages(&self, idx: &Index) -> Result<Vec<PackageRef>>;
    fn prune(&self, idx: &Index, keep: &PkgSet, key: &dyn Signer) -> Result<Vec<GeneratedFile>>;
    fn resign(&self, idx: &Index, key: &dyn Signer) -> Result<Vec<GeneratedFile>>;
    fn generate(&self, pkgs: &[PackageMeta], opts: &GenOpts, key: Option<&dyn Signer>) -> Result<Vec<GeneratedFile>>;
}

trait BlobStore { /* put_stream, put_hardlink(path), get, exists, delete, iter — S3 later (D2) */ }
```

## Candidate dependencies (verify licence and maintenance in phase 0)

| Purpose | Candidate | Note |
|---|---|---|
| Async / HTTP server | `tokio`, `axum`, `tower-http` | `ServeDir` supports Range and HEAD |
| HTTP client | `reqwest` with rustls | basic/bearer auth, client certs, proxy |
| rsync | system `rsync` via `tokio::process` | parse `--itemize-changes` / `--out-format` for progress and per-file errors |
| DB | `sqlx` 0.9 (SQLite) | 0.8 bundles an SQLite with RUSTSEC-2026-0459; 0.9 needs Rust 1.94 (MSRV) |
| CLI | `clap` | |
| UI | static HTML/CSS/ES module via `include_str!`, client of the REST API (phase 6) | no Node toolchain in the build (Node only for the Playwright tests) |
| XML | `quick-xml` | streaming parse **and** streaming element-filtering for prune |
| YAML (modules.yaml) | `serde_yaml`-successor / `yaml-rust2` | multi-document streams; evaluate |
| Compression | `flate2`, `liblzma`, `zstd`, `bzip2` | |
| RPM headers | `rpm` (rpm-rs) | MIT/Apache |
| Debian | `debian-packaging` or `deb822-*` crates | evaluate; fallback is an in-house deb822 parser |
| OpenPGP | `pgp` (rPGP) | MIT/Apache |
| Secrets at rest | `chacha20poly1305` / `aes-gcm` | master key file |
| OIDC | `openidconnect` | MIT/Apache |
| LDAP | `ldap3` | MIT/Apache, async, StartTLS/LDAPS with rustls |
| Passwords | `argon2` | |
| Time | `jiff` | `chrono` is flagged unmaintained (RUSTSEC-2026-0543) |
| Scheduling | own small cron parser on `jiff` | cron crates depend on `chrono` |
| Logging / metrics | `tracing`, `metrics` + Prometheus exporter | |
| API docs | `utoipa` | |
| Packaging | `cargo-deb`, `cargo-generate-rpm`, `cross` or `cargo-zigbuild` | |

---

## Phase 0 – Foundation

**Tasks**
- Create the Cargo workspace and crates. Add `LICENSE` (BSD-3-Clause), README and CONTRIBUTING.
- CI (GitHub Actions; images to ghcr.io): `fmt`, `clippy -D warnings`, `cargo nextest`, `cargo-deny` (licences, advisories), MSRV check. **Build the static musl binary (x86_64 + aarch64) from day one.**
- `rr-core`: bootstrap config loading, error types, checksum types, master-key handling and secret encryption.
- `rr-store`: `BlobStore` trait and local implementation (streaming put with hashing + atomic rename; `put_hardlink` for rsync staging), tree materialisation (hardlink → reflink → copy), atomic symlink switch.
- `rr-db`: schema and migrations: `remote`, `repository`, `snapshot`, `snapshot_entry`, `skip_entry(remote_id, path, reason, first_seen, last_checked)`, `publication`, `signing_key`, `job`, `service_account`, `api_token`, `session`, `audit_log`.
- Logging: text/JSON output, plus a per-job file layer.
- Test fixtures: generator for tiny RPM and APT repos signed with a test key. Test HTTP server with fault injection (timeouts, 5xx, 401/403/404 for selected paths, truncation, content changing mid-sync) and **basic auth**. Test rsync daemon container (with and without auth).

Crates are created in the phase that first needs them, not all up front.

**Exit criteria**: CI is green and produces static binaries. The pool and atomic publish are covered by tests, including a concurrent-reader test.

**Status: done.** Results:
- Crates `rr-core`, `rr-store`, `rr-db`, `rr-testkit` and the `rustyrepo` binary (`init`, `config check`, `version`).
- MSRV is 1.94 (required by sqlx 0.9). The static musl binary is about 6.6 MB.
- Blobs are stored read-only (0444), so a hardlinked tree cannot modify the pool. As a consequence, rsync must never be run with `--perms`/`--inplace` on staging (phase 1).
- The fixture script `tests/fixtures/make-rpm-fixtures.sh` builds two signed generations of a small RPM repo (v1 gzip, v2 xz) with comps and updateinfo.
- Added task: switch to a faster allocator for the musl build (musl's malloc is slow with many threads) in phase 7.

## Phase 1 – RPM mirror (CLI), all transports

**Tasks**
- `rr-fetch` HTTP(S): concurrency, resume, retry/backoff, mirror failover, metalink/mirrorlist, proxy, conditional GET, bandwidth limit. Auth: basic, bearer, client certificate. Classify outcomes as Ok / Inaccessible / Failed (concept §4.5).
- `rr-fetch` rsync: subprocess wrapper with a persistent per-remote staging dir and two-stage fetch (metadata, then `--files-from`). `--password-file` and SSH key support (passed via env/args, never on a command line visible in logs). Explicit safe flag set (no `--inplace`/`--append`). Per-file error parsing for the Inaccessible classification. Hardlink ingest into the pool. Timeouts and cancellation (kill the process group).
- `rr-fetch` file://.
- `rr-rpm` parse: `repomd.xml`, `primary.xml.*` (streaming), all compressions, `location href` and `xml:base`, **path-traversal protection**.
- `rr-pgp`: verify `repomd.xml.asc`.
- `rr-sync`: pipeline for strategy `mirror` (concept §4.4). Mirror all files that `repomd.xml` references.
- Snapshots, auto-following publications, retention of old `repodata/*`.
- CLI: `apply -f`, `export`, `sync <repo>` (in-process, with a lock file), `snapshot list`, `publish`, `gc`, `import <dir>`, `verify`.
- Job statistics (new, reused, failed, skipped, bytes, duration).

**Exit criteria**
- Mirror Rocky 9 BaseOS + AppStream (via HTTPS **and** via rsync from a public mirror) and EPEL 9. `dnf` in a container installs from them.
- A no-change re-sync transfers only top-level metadata. With rsync, it transfers no package data.
- A killed sync leaves the previous publication intact and resumes without re-downloading.
- `import` of an existing reposync tree downloads no packages.
- Throughput is at least on par with `dnf reposync` (HTTP) and plain `rsync` (rsync).

**Status: done.** Results and deviations:
- Implemented: `rr-rpm` (repomd/primary/.treeinfo parsers, gz/xz/zstd/bz2), `rr-pgp` (detached signature verification with rPGP), `rr-fetch` (HTTP(S) with retries, mirror failover, Range resume, rate limit, basic/bearer auth, client certificates, mirrorlist/metalink; rsync with two-stage fetch, hardlink ingest, staging cleanup; `file://`), `rr-sync` (apply/export, mirror sync, snapshots, atomic publish with retained old metadata, retention, GC, import, verify, locks), CLI commands `apply`, `export`, `remote`, `repo`, `sync`, `snapshot`, `publication`, `publish`, `unpublish`, `gc`, `import`, `verify`, `job`.
- "No change" is detected by the checksum of `repomd.xml` (+ signature) rather than HTTP conditional requests. That costs a few KB per run and also works for rsync and `file://`.
- rsync uses `--checksum` for single top-level files (`repomd.xml` may keep its size between updates and defeat rsync's quick check). Bulk transfers use the quick check plus our own verification.
- Old repositories with SHA-1 checksums: a `checksum_alias` table maps them to pool blobs, so neither re-syncs nor imports download again.
- `xml:base` locations are rejected (not supported in v1).
- Added task: `dnf` compatibility test (`tests/compat/dnf.sh`, CI job `compat`) installs a package with `gpgcheck=1` and `repo_gpgcheck=1`.
- Test fixtures are built with `AutoReq: no`, so `dnf` can install them into an empty root.
- rustls uses the `ring` provider (builds without cmake for musl). rustls marks it deprecated (no post-quantum key exchange); evaluating `aws-lc-rs` is added to phase 7.

## Phase 2 – RPM prune, re-sign, rebuild; createrepo replacement

**Tasks**
- Signing keys (`rr-pgp`): generate/import/export/rotate, encrypted at rest, external signer command. CLI `key …`. Publish the public key into each publication.
- **Strategy `mirror` + `resign`**: sign the unchanged `repomd.xml`.
- **Skip list and safeguards** (format-independent, in `rr-sync`): `on_inaccessible`, `recheck_inaccessible`, `max_inaccessible`, warning on newly inaccessible packages, skip report per snapshot, CLI `skips list|recheck <remote>`.
- **Strategy `prune` (RPM)**: streaming element filter over `primary`/`filelists`/`other` keyed by `pkgid`; pruning of `updateinfo.xml` and `modules.yaml`; comps passed through; recompress (keeping the upstream compression type); new `repomd.xml` (checksum, open-checksum, size, open-size, timestamp; **drop** sqlite DB entries, or regenerate them as an option); sign.
- Filters for `prune`: arch, name globs/regex, keep newest N (`rpmvercmp`, property-tested against `rpmdev-vercmp`), date range.
- **Strategy `rebuild` (RPM)**: RPM header reading into `PackageMeta` (NEVRA, checksums, header range, deps including weak and rich deps, files with the primary filter rule, changelogs). Streaming XML writers, `repomd.xml`, optional sqlite DBs. Incremental mode via a `PackageMeta` cache keyed by blob hash. Merging of comps/updateinfo/modules from several sources.
- **Uploads (D1), CLI**: `rustyrepo upload <repo> *.rpm` and `rustyrepo remove <repo> <nevra>` create a new snapshot. Optional verification of package signatures against configured keys.
- Standalone `rustyrepo createrepo [--update] [--compress-type …] <dir>`.
- Optional `repoclosure`-like report for pruned/filtered repos (warning only).

**Exit criteria**
- **Vendor repo test** (fixture that mimics it: basic auth, ~40% of packages return 403): the sync succeeds, skips exactly the inaccessible packages, and the second run does not request them again. `dnf install` works for the remaining packages with `repo_gpgcheck=1` and our key, and package `gpgcheck=1` keeps using the vendor key. Exceeding `max_inaccessible` (e.g. wrong password → everything returns 401) fails the job and keeps the old snapshot.
- A test against the **real vendor repository** on the dev VM passes.
- The semantic diff of `rebuild` output against `createrepo_c` is clean on Rocky 9, EPEL 9 and openSUSE Leap. The semantic diff of `prune` output against the upstream (minus the pruned packages) is clean.
- `dnf module` (EL9) and `dnf updateinfo` work on pruned and rebuilt repos.
- `createrepo` on a 20k-package directory is not slower than `createrepo_c`. Incremental runs are much faster.

**Status: done.** Results and deviations:
- Implemented: signing keys (`key generate|import|add-external|export|list|delete`; RSA 4096 or Ed25519; secret keys sealed with the master key; external signer command for HSM/agent setups); `mirror` + `resign`; skip list with `on_inaccessible`, `recheck_inaccessible`, `max_inaccessible` and warnings for newly inaccessible packages (CLI `remote skips|recheck`); `prune` with streaming record filters for primary/filelists/other, updateinfo and modules.yaml pruning, comps passed through, same compression as upstream; filters (arch, include/exclude globs, keep newest N, build-date range); `rebuild` from an upstream selection and/or uploads; uploads (`upload`, `remove`, `repo uploads`) with optional package signature policy (`upload_gpg_keys`); standalone `createrepo [--update] [--compress-type] [-g] [--keep-all-metadata]`.
- Vendor scenario test (fixture with basic auth and 403 on part of the packages): skips exactly the inaccessible packages, does not request them again until the recheck is due, and publishes metadata signed with our key. `dnf install` works with `repo_gpgcheck=1` (our key) and `gpgcheck=1` (vendor key); the inaccessible package is not offered. Exceeding `max_inaccessible` and a wrong password both fail the job and keep the previous snapshot.
- RPM headers are read by our own parser instead of the `rpm` crate (small, no extra dependencies, full control over hostile input). Output follows createrepo_c's rules (requires filtering, libc handling, `pre`, ghost directories, unique changelog timestamps). The semantic diff against createrepo_c is **clean on 64 real Rocky 9 BaseOS/AppStream packages** (including glibc, systemd, kernel-core, perl, java, firefox) and on the fixtures (test `createrepo_compat`). `tests/compat/mdcompare.py` does the comparison.
- `rpmvercmp` matches librpm 4.20 on 3000 random version pairs (fixture `rpmvercmp-cases.tsv`) and on rpm's own test cases.
- Prune on real data: Rocky 9 AppStream (7914 packages, modules) pruned to 16 packages; `dnf module list` shows only the streams whose packages are present.
- Performance: `createrepo` on 64 packages / 300 MB takes 0.4 s, like createrepo_c (0.45 s); an `--update` run takes 0.1 s. SHA-1/256/384/512 now use ring (twice as fast as the portable `sha2` code on CPUs without SHA extensions), which also speeds up every download.
- Rocky 9 BaseOS full mirror over HTTPS: 1887 packages (6 GB) in 6.5 minutes (about 16 MB/s, limited by the network). The run then hit ENOSPC on the VM's tmpfs while fetching installer images; the error was reported cleanly and nothing was published.
- Not generated: sqlite databases (`*_db`) and zchunk files. dnf and zypper work with the XML metadata; pruned repositories drop these entries.
- Key rotation is "generate a new key, point the repository's `signing_key` at it, sync": old snapshots keep their signatures.
- Moved to phase 7: the `repoclosure`-like report (needs lookaside repositories to avoid false positives); merging comps/updateinfo from several remotes in one `rebuild` repository (currently at most one remote plus uploads); the semantic diff on EPEL 9 and openSUSE Leap with a zypper container test; the 20k-package `createrepo` benchmark.
- Pending on the user's side: the test against the real vendor repository (needs the credentials).

## Phase 3 – APT support

**Tasks**
- Parse deb822; verify `InRelease` (clearsigned) and `Release.gpg`; `by-hash`.
- `mirror` (and `resign`): suites × components × architectures, optional Sources/Contents/i18n/dep11/debian-installer, dedup across suites. HTTP and rsync transports.
- `prune`: filter `Packages` stanzas (plus `Sources`/`Contents`), recompress, new `Release` with all hash sections and `Acquire-By-Hash: yes`, sign `InRelease` + `Release.gpg`. Skip list and safeguards are reused from phase 2.
- `rebuild` and uploads: read `control` from `.deb` (ar + tar + gz/xz/zst); generate `Packages`/`Release`. Filters with `dpkg --compare-versions` semantics (property-tested against dpkg).
- Keep the previous snapshot's index files in `by-hash/`.

**Exit criteria**
- Mirror Debian trixie and Ubuntu 24.04 over HTTPS and rsync. `apt update && apt install` works in containers, including during a publication switch (race test).
- A pruned/re-signed vendor-style fixture and a rebuilt upload repo work with `signed-by=` our key.

**Status: done.** Results and deviations:
- New crate `rr-deb`: deb822 parser, dpkg version comparison (matches dpkg 1.22 on 3000 random pairs, fixture `dpkg-version-cases.tsv`), Release/InRelease with all hash sections, Packages/Sources entries, `.deb` control extraction (ar + tar with gz/xz/zst) and Packages stanzas identical to `apt-ftparchive`.
- `mirror` (+ `resign`), `prune` (skip list and safeguards shared with RPM, filters with dpkg semantics, Sources filtered by source package, i18n passed through; Contents, dep11 and cnf are left out since phase 7, as they describe packages the repository does not have) and `rebuild` from uploads (`apt.suite`, `apt.component`, `apt.architectures`, `apt.origin`, `apt.label`). `rebuild` with an upstream selection is RPM-only for now; use `prune` for APT.
- Indexes listed in the previous snapshot's Release remain available under `by-hash/` (test: every index of the old Release is reachable by hash after the switch), so `apt update` during a publication switch does not fail.
- Real data: Debian trixie-updates mirrored over HTTPS and rsync (identical result) and installed from with apt; Debian trixie `main` pruned to 87 packages (68830 listed) and re-signed: `apt install hello cowsay sl` works in a clean `debian:trixie` container with only our repository and `Signed-By:` our key; Ubuntu noble-backports (main + universe, 461 packages, 1.1 GB) mirrored in 36 s, `apt-get download` works in an `ubuntu:24.04` container. apt compat tests on the fixtures: `cargo test -p rr-sync --test compat_apt -- --ignored`.
- Fixes found with real data: OpenPGP keys with third-party certifications (Debian) and GnuPG trust packets in old keyrings (Ubuntu) were rejected — now only self-signatures and subkey bindings are checked, and trust packets are skipped; the rsync transport follows symlinks (Debian's `InRelease`) and uses `--ignore-times` instead of `--checksum`, which many public rsync servers refuse; cached skip entries are ignored once `on_inaccessible` is no longer `skip`.
- Not done: Ubuntu 24.04 full mirror (size; the code path is the same as Debian's) and debian-installer indexes (excluded by default).

## Phase 4 – Daemon, API, scheduler, content server, packaging

**Tasks**
- `rr-jobs`: DB job queue (one per repo, global limit), workers, cancellation (including killing rsync subprocesses), restart recovery, job logs, retention.
- Scheduler: per-repo cron expressions, missed-run policy, jitter.
- Content listener: `public/` with Range/HEAD/ETag, optional directory listing, optional per-publication basic auth / IP allowlist.
- Admin listener: REST API `/api/v1` (remotes, repos, sync, jobs, snapshots, promotion, skips, keys, uploads), OpenAPI, SSE job logs, `/metrics`, `/healthz`, `/readyz`. In this phase it is protected by service-account tokens only. Full auth follows in phase 5.
- The CLI uses the API when a daemon is configured.
- **Packaging (D6)**: systemd unit with sandboxing; `.rpm` (EL 8–10) and `.deb` (Debian 12–13, Ubuntu LTS) with a system user, directories, `Recommends: rsync`; a container image (non-root, volume, includes rsync + openssh-client). Install/upgrade/remove tests in containers for each package. Signed release artefacts.

**Exit criteria**: a scheduled sync runs unattended for one week on the dev VM, installed from our own `.rpm`/`.deb`, with several repos including the vendor repo. The container image runs the same setup. Restarting during a sync corrupts nothing.

**Status: done, except the one-week observation.** Results and deviations:
- New crate `rr-jobs`: job queue in the database (one job per repository, `max_parallel_jobs`, gc/verify run alone), cancellation by dropping the job future (rsync children are killed), restart recovery that leaves jobs of running CLI processes alone, own cron parser (5 fields, DST-aware, tested), scheduler with `missed_runs = run-once|skip`, stable per-repo jitter and a maintenance window (gc + log retention).
- New crate `rr-web` (axum): content listener (Range, ETag/If-None-Match/If-Modified-Since, HEAD, directory listing, per-publication CIDR allow list and content users with Argon2 passwords), admin listener with 34 API routes, OpenAPI 3.1 document checked against the route table in a test, SSE job logs, Prometheus metrics, `/healthz`, `/readyz`, optional TLS (rustls). API access with service-account tokens (`rustyrepo token`, stored as SHA-256).
- `rustyrepo serve` with `sd_notify` (`Type=notify`), graceful shutdown (60 s for running jobs). The CLI talks to the API with `--server`/`RUSTYREPO_SERVER` (+ `RUSTYREPO_TOKEN`); `job log --follow` streams. `rustyrepo health` for container health checks. Promotion and repository deletion moved into `rr-sync` so CLI and API share them.
- Bug found by the parallel queue: two repositories downloading the same upstream file at once wrote to the same partial file in the pool. Partial files are now locked (`flock`) and a second writer uses its own temp file.
- Packaging: static musl binary (`[profile.dist]`, 24 MB), `.deb` (cargo-deb) and `.rpm` (cargo-generate-rpm) with system user, directories, master key `0640 root:rustyrepo`, config marked as conffile, hardened systemd unit (`systemd-analyze security`: 1.2 OK), container image on `debian:trixie-slim` (uid 10001, rsync + openssh-client, master key in the volume, health check). `packaging/test-packages.sh` installs, runs the daemon as `rustyrepo`, uses the API, upgrades (config, key and database kept), removes and purges on Debian 12/13, Ubuntu 22.04/24.04 and AlmaLinux 8/9/10, and starts the image twice on one volume — all pass.
- GitHub: `ci.yml` gains the apt compat tests and the package tests; `release.yml` (tag `vX.Y.Z`) builds x86_64 and aarch64 on native runners, signs every artefact with Sigstore (cosign bundles), adds build provenance attestations, pushes a signed multi-arch image with SBOM to ghcr.io and creates the GitHub release. Not run yet: there is no GitHub remote.
- E2E test (`crates/rustyrepo/tests/daemon.rs`): daemon process with scheduler catch-up, remote CLI, `kill -9` during a sync (restart: job marked interrupted, `verify` clean), SIGTERM shutdown.
- Pending: the one-week unattended run. Started 2026-12-21 on the dev VM from our `.deb` (`systemctl enable --now rustyrepo`): Debian trixie-updates over HTTPS (every 4 h) and over rsync (every 6 h), AlmaLinux 9 extras (every 4 h) and an AlmaLinux 9 BaseOS subset pruned and re-signed with our key as a stand-in for the vendor repository (daily); configuration in `/etc/rustyrepo/repos.toml`. Before the run, dnf in `almalinux:9` (with `repo_gpgcheck`, our key plus the vendor key) and apt in `debian:trixie` worked against all of them. Check with `rustyrepo job list` and `journalctl -u rustyrepo` around 2026-12-28. The vendor repository itself is not reachable from the dev VM.

## Phase 5 – Authentication and authorisation (D3)

**Tasks**
- `rr-auth` core: roles (`admin`, `operator`, `viewer`), an RBAC middleware on every API route, server-side sessions, CSRF protection, login rate limiting and lockout backoff, audit log entries for every auth event.
- **Break-glass `root`**: argon2id password set with `rustyrepo init` / `rustyrepo root reset-password`; `rustyrepo root reset-password` (local only, needs DB file access); source-network allowlist; no API tokens; short sessions; WARN audit and UI banner on every login; optional webhook.
- **OIDC**: discovery, Authorization Code + PKCE, ID token validation, claim-to-role mapping, logout, and handling of an IdP that is unreachable at startup (OIDC is then degraded, root still works).
- **LDAP**: LDAPS/StartTLS, service bind → search → user bind, group-to-role mapping (`memberOf`, or a group search with nested-group support for AD via `LDAP_MATCHING_RULE_IN_CHAIN`), connection pooling, timeouts.
- **CLI login** for LDAP users (`rustyrepo login` gives a short-lived token). For OIDC, use the device authorization grant if the IdP supports it, otherwise a personal token created in the UI.
- API tokens: personal (with expiry, re-validated against LDAP, revocable) and service accounts (scoped to a role and optionally to repositories). Tokens are stored hashed.
- Test stack in `compat/`: Keycloak (OIDC), OpenLDAP (with the `memberOf` overlay, plus a group-search variant), and a Samba AD DC (nested groups via `LDAP_MATCHING_RULE_IN_CHAIN`). Windows AD is tested manually before 1.0.0 (no CI container exists); Samba AD covers the same LDAP dialect.

**Exit criteria**
- Login works through OIDC and LDAP against the test stack, and roles are applied correctly.
- With the IdP and LDAP stopped, only `root` can log in, and it is audited.
- Root is refused from a disallowed network.
- An authorisation test matrix (every route × every role) passes.
- An external security review of the auth code is done before 1.0.

**Status: done, except the external review (before 1.0) and a manual test against Windows AD.** Results and deviations:
- New crate `rr-auth`: roles, argon2id, login limiter (per user and per source address, doubling lockout), JWT verification with `ring` (aws-lc-rs since phase 7) (RS256/384/512, PS256/384/512, ES256/384, EdDSA; `alg: none` and HMAC refused), OIDC relying party written against the specs instead of a large OIDC crate (discovery, Authorization Code + PKCE, nonce, ID token checks, key rotation, groups from the ID token or userinfo, device grant **with PKCE** – Keycloak requires it when the client enforces S256 –, RP-initiated logout), LDAP via `ldap3` with rustls (service bind → search → user bind; `memberOf`, group search, AD `LDAP_MATCHING_RULE_IN_CHAIN`; disabled AD accounts; filter escaping; failover over several URLs; empty bind passwords refused).
- Server-side sessions (cookie `rr_session`, SHA-256 stored, idle and absolute timeout), CSRF header for cookie requests, OIDC login bound to the browser by a cookie (login CSRF), local `return_to` only. Every route has an access level in the route table (public, authenticated, personal, viewer/operator/admin); the middleware refuses routes missing from it, and `x-required-role` is in the OpenAPI document.
- Tokens: service accounts with a role (now required), optional repository scope and expiry; personal tokens (always expire, at most the user's role). LDAP tokens are re-checked against the directory (cached); if the directory is unreachable they fail with 503 (fail closed). OIDC tokens are revoked when the user logs in without a mapped group.
- Root: password (min. 12 characters) only via `rustyrepo root reset-password` on the host, source networks (`auth.root.allow`, `trusted_proxies` for `X-Forwarded-For`), 15-minute sessions, no tokens, WARN audit and optional webhook for every attempt. The package scripts no longer prompt (`init </dev/null`); the container sets it from `RUSTYREPO_ROOT_PASSWORD_FILE`.
- Added task: local CLI commands run as root re-execute as the owner of the data directory (setpriv), so they cannot leave root-owned database journals, logs or pool files behind.
- CLI: `login` (LDAP password or `--oidc` device flow; token stored per server in `~/.config/rustyrepo/credentials.json`, 0600), `logout`, `root reset-password`, `auth test-ldap|test-oidc`, `session list|end`, `token create --role --repo --expires`; tokens, content users and sessions also through the API.
- Tests: route × role matrix (53 routes, anonymous/viewer/operator/admin/scoped token), root session + CSRF + logout + lockout, root networks behind a trusted proxy, OIDC browser and device login against a mock provider (also the CLI binary end to end), IdP and LDAP down → only root logs in. `tests/compat/auth.sh` starts OpenLDAP (memberOf overlay, StartTLS/LDAPS with a test CA), a Samba AD DC (nested groups, disabled account) and Keycloak 26 (realm import) and runs the ignored tests: LDAP roles, injection attempts, failover, wrong CA, token re-validation after group changes, Keycloak browser login through the real login form, device login with consent, logout URL. Also a CI job.
- Not done: Windows AD (no container; Samba AD speaks the same LDAP dialect) – manual test before 1.0; external security review before 1.0.

## Phase 6 – Web UI

**Tasks** (askama + htmx, server-rendered):
- Login page (OIDC button, LDAP form, root link only for allowed networks).
- Dashboard: repos with last sync status and age, running jobs, disk usage, warnings (newly inaccessible packages, failed syncs).
- Remotes/repos: CRUD, test connection (including auth), trigger sync. Secrets are write-only.
- **Skip report** per remote: inaccessible packages, reason, last check, force recheck.
- Snapshots: list, diff (packages added/removed/updated/skipped), promote.
- Uploads (drag & drop) and package removal for `rebuild` repos.
- Jobs: list and filters, live log (SSE), cancel.
- Signing keys (public key download), service accounts and tokens, audit log.

**Exit criteria**: every daily operation can be done in the UI. Playwright tests for the main flows run in CI against a seeded daemon with the auth test stack.

**Status: done.** Results and deviations:
- **Deviation – no askama/htmx:** the UI is a small static client (HTML, CSS, one ES module without dependencies or build step, compiled into the binary, served at `/ui/` on the admin listener) that uses the REST API with the session cookie and the CSRF token. Reasons: one authorisation path (the route table of phase 5) instead of a second set of server-rendered handlers that would each need their own checks; the UI cannot do anything the API does not allow; no template engine or JavaScript toolchain in the build. The UI hides actions the role cannot do, the API refuses them anyway (tested).
- Security: strict CSP (`default-src 'none'`, scripts/styles only from the server, no inline code, `frame-ancestors 'none'`), `nosniff`, `X-Frame-Options`, `Referrer-Policy: no-referrer` on every admin response; text reaches the DOM only via `textContent` (a test rejects markup injection APIs in the script); links only to the UI and the API.
- Login page: OIDC button, LDAP form, root only when the client network may use it (`/auth/providers` now reports this per client). OIDC callback errors redirect browsers to the login page with the message.
- Added API tasks: `POST /remotes/{name}/test` (connection test with the remote's credentials, TLS and proxy; fetches and verifies the top-level metadata, no snapshot; also `rustyrepo remote test`), `GET /snapshots/{id}/diff` (packages added/removed/updated by name and architecture, skipped packages of the sync, changed metadata; also `rustyrepo snapshot diff`), `/status` with disk space and warnings (failed last jobs, packages newly inaccessible in the last 7 days, disk below 10 %, root logins in the last 24 h – the "banner" of §4.11), audit log filters (`action` prefix, `actor`). Repository scope of tokens now also covers `/snapshots/{id}`.
- Remotes and repositories are edited through `POST /apply` with one item (dry-run preview in the form). Fixed on the way: a redacted secret (`<redacted>`, from `export` or the API) is kept instead of being stored as the password; without a stored secret it is refused.
- Pages: dashboard (auto-refresh), repositories (overview, snapshots with compare/delete, uploads with drag and drop and removal, jobs), remotes (configuration, connection test, skip report with recheck), snapshot changes and file list, publications with promotion, jobs with filters and live log (SSE) and cancel, signing keys (generate, download), access (service tokens shown once, personal tokens, content users, sessions), my account (personal tokens), audit log. Three colour schemes chosen in the UI (fancy: rusty metal plates; boring bright; boring dark) with an embedded font and textures (licences in `NOTICE`), session notices in a bar at the bottom, keyboard-usable controls, labelled form fields.
- Tests: `tests/ui/run.sh` starts OpenLDAP and Keycloak (shared with `tests/compat/auth.sh` via `tests/compat/auth/stack.sh`), a daemon with LDAP and OIDC login and file:// upstreams, and runs Playwright (Chromium): login methods and refusals, break-glass banner, the complete admin flow (key, remote with signature check and connection test, repository with two publications, sync with live log, upstream update and second sync, snapshot comparison, promotion checked on the content listener, uploads and removal, scoped service token used and revoked, content user, sessions, audit filter, dashboard), viewer and operator limits including direct API calls and CSRF, Keycloak login with personal token and logout at the provider, OIDC user without a mapped group. `RR_UI_SCREENSHOTS=1` stores screenshots of the main pages in all colour schemes; `RR_UI_PORT` and `RR_UI_CONTENT_PORT` move the test daemon to other ports. CI job `ui`.

## Phase 7 – Hardening and release 1.0

**Tasks**
- From phase 2: `repoclosure`-like report with lookaside repositories; merging comps/updateinfo from several remotes in `rebuild`; semantic diff against createrepo_c on EPEL 9 and openSUSE Leap plus a zypper container test; `createrepo` benchmark on 20k packages.
- Evaluate switching rustls from `ring` to `aws-lc-rs` (post-quantum key exchange) for all targets, including musl.
- Fuzzing of all parsers (XML, deb822, RPM header, ar/tar, rsync output). Tests against hostile upstreams: path traversal, oversized files, decompression bombs, symlinks in rsync trees (the rsync flag set must not follow or create links outside staging).
- Performance profiling of large repos (EPEL, Ubuntu universe); memory budget tests for streaming. Use a faster allocator (e.g. mimalloc) in the musl build.
- GC dry-run and disk usage reports; scheduled pool integrity checks.
- Documentation: admin guide, auth setup (OIDC/LDAP examples), vendor-repo/prune guide (including client configuration with our key), migration guide from reposync/createrepo_c/debmirror/rsync scripts, API reference, security notes.

**Exit criteria**: all compat tests pass on all target client distributions. No open critical issues. A signed 0.1.0 release with all four artefact types is published. Version 1.0.0 is reserved for the finished product, after further iterations and more extensive testing.

**Status: done, except publishing the release and the items carried over from phases 2, 4 and 5 (below).** Results and deviations:
- Hostile upstreams: downloads stop at the announced size (64 MiB without size and checksum, 64 GiB with a checksum only), mirror lists at 1 MiB, decompression of upstream metadata at the declared open-size (else 200×). Files in the rsync staging directory must be regular files inside it.
- Fuzzing (`fuzz/`, cargo-fuzz, nightly for five minutes per target): rpm-md metadata, RPM headers, Debian metadata and packages, versions, cron, rsync output, JWT/JWKS and the closure parsers. Findings, all fixed: an RPM header whose string-array count made the parser reserve 5 GB (counts no longer size allocations); `glob_match` was exponential on patterns with many `*` (now linear with backtracking).
- Scheduled maintenance never fired (the scheduler's state row for it violated a foreign key, and the error was ignored); system schedules now have their own table. New: weekly pool verification (`scheduler.verify`), warning `verify_failed`. Disk usage report (`rustyrepo usage`, API, storage page) and GC dry run (CLI, API, UI).
- Dependency closure (`rustyrepo closure`, API, "Dependencies" tab) with lookaside repositories, rpm (rich dependencies, file provides, rpmdsCompare overlap) and APT (per architecture, `Multi-Arch: foreign`, `:any`). Compared with `dnf repoclosure` on AlmaLinux 9 BaseOS + AppStream: identical except modular filtering and `(A if B)` with B absent, which we treat as satisfied (deliberate). Debian trixie main: 1 unresolved (real), 0.23 s.
- `rebuild` combines several remotes in priority order (first NEVRA wins; updateinfo, comps and modules merged).
- Client tests in containers (`tests/compat/clients.sh`, nightly): dnf on AlmaLinux 8/9/10 and Fedora, zypper on openSUSE Leap 15.6, apt on Debian 12/13 and Ubuntu 24.04 install from a mirror, a re-signed prune and a merged rebuild (group install, advisories) with all signature checks on. All eight pass.
- Semantic diff against createrepo_c (`tests/compat/compare-createrepo.sh`, deterministic samples from `tests/compat/sample.py`): EPEL 9 (2000 packages) and openSUSE Leap 15.6 (1000 packages) have 0 differences in primary, filelists and other. Fixed on the way: dependency versions with several dashes are split at the first dash, like createrepo_c.
- Performance (12 cores, no SHA extensions): createrepo of 20,000 packages 2.3 s / 275 MiB peak (createrepo_c 2.6 s / 321 MiB); a no-op `--update` 1.6 s (createrepo_c 3.6 s). Before: 5.3 s / 938 MiB; the raw RPM headers were kept and the update cache was copied and written single-threaded. The cache is now only written with `--update`, in parallel.
- Allocator: musl's malloc made the static binary three times slower (7.1 s for the 20k createrepo); with mimalloc it is as fast as glibc. Peak memory is higher (430 MiB); `MIMALLOC_PURGE_DELAY=0` trades it back for about 70 % more time.
- rustls now uses aws-lc-rs: post-quantum hybrid key exchange (X25519MLKEM768) is offered first, ring (deprecated in rustls) is out of the dependency tree. Builds for musl without cmake; +2.2 MB binary, no speed difference; licences pass `cargo deny`.
- Memory budget (`tests/perf/memory-budget.sh`, nightly): EPEL 9, AlmaLinux 9 AppStream, Debian trixie main and Ubuntu noble universe pruned to one package each stay at 68–154 MiB peak (budget 384 MiB). Found on the way: APT prune now leaves out Contents, dep11 and cnf (they describe packages the repository does not have) and fetches one compression variant per index — Ubuntu universe 52 MiB downloaded instead of 393 MiB.
- Documentation: `docs/admin-guide.md`, `docs/auth.md`, `docs/vendor-repositories.md`, `docs/migration.md`, `docs/api.md` (endpoint table generated by `tests/docs/api-table.py`, whose `--check` in CI compares the OpenAPI document, the route table and the router) and `docs/security.md`. Every command, flag and key was checked against the code and the binary; the configuration examples pass `config check` / `apply --dry-run`.
- Fixed from the documentation review: `gc` deleted blobs hardlinked by `import --link` at once (they kept the old mtime; the grace period now uses the later of mtime and ctime); anyone reaching the admin listener could lock `root` out (failures from disallowed networks now count only against the address); content basic auth is rate limited per address and successful argon2 verifications are cached; the content listener serves only what resolves below `public/` or `trees/`; `ldap://` without StartTLS to non-loopback hosts needs `allow_plaintext = true`; the CLI warns before sending credentials over plain HTTP; the master key is refused as a remote credential file; API and CLI agree on the key algorithm default (RSA 4096), content-user names and audit actions; `directory_listing` defaults to `false` whether or not `[content]` is written; OpenAPI fixes (token response, publish source).
- Known and documented, not changed for 0.1.0: OIDC personal tokens are not re-validated against the provider until they expire; the OIDC principal defaults to `preferred_username` (mutable in Entra ID; `sub` can be configured); uploads have no size limit; `/metrics` needs no login; sealed secrets are not bound to their row; LDAP opens a connection per login (no pool); `prune` passes comps through unchanged (groups may name absent packages; dnf skips them); a package already in the pool is reused without asking upstream, so access the vendor withdraws later is not noticed for it (decided: intended, already licensed packages stay; removal is manual); repository-scoped tokens cannot promote publications.
- Release preparation: version 0.1.0 (first MVP release; 1.0.0 only for the finished product), `CHANGELOG.md` as release notes (the release workflow refuses a tag without a dated section).
- Not done: publishing the signed release (the repository is `joernott/rustyrepo` since phase 8; still to do: push, date the CHANGELOG section, tag `v0.1.0`; the release workflow refuses the tag while the placeholder or an undated section remains). Carried over and still open: the one-week unattended run (phase 4, until about 2026-12-28; the installed build predates the maintenance fix, so no scheduled gc ran there), the test against the real vendor repository (phase 2, needs credentials), the manual Windows AD test and the external security review of the auth code (phase 5).

## Phase 8 – Configuration directory, reload, logging, key import

Requirements that came up before the first release.

**Tasks**
- Configuration for configuration management (Puppet): several YAML files in one directory, merged in the order of the file names; a command that makes the daemon reload it.
- Structured JSON log, to standard output (systemd, Docker) or to a log file.
- Configurable timeout for staying logged in, default 8 hours.
- Use existing signing keys, not only generated ones.

**Exit criteria**: a daemon installed from the packages is configured only through files in `/etc/rustyrepo/conf.d`, including its remotes, repositories and signing key, and picks up changes with `rustyrepo reload` without a restart.

**Status: done.** Results and deviations:
- Configuration directory `/etc/rustyrepo/conf.d` (`crates/rr-core/src/config_load.rs`): every `*.yaml`/`*.yml` file is read in name order and merged, mappings key by key, scalars and lists replaced; hidden files and leftovers such as `.dpkg-old` are ignored. Errors name the file that set the offending key. The packages install `00-rustyrepo.yaml` instead of `rustyrepo.toml`; a single YAML or TOML file is still accepted with `-c`, and an existing `/etc/rustyrepo/rustyrepo.toml` is used if the directory does not exist. `rustyrepo config check` prints the merged configuration as YAML and the files read.
- Declarations: the files may contain `remotes`, `repositories` and `signing_keys` as mappings by name (a list with `name`, and the singular keys, are accepted). The daemon applies them at start and on reload (create and update, never delete); a failing declaration at start is logged and does not stop the daemon. `rustyrepo apply` without `-f` applies them from the command line; `apply -f` takes a YAML file, a directory or a TOML file; `export` prints YAML (`--toml` for the old form). The API takes YAML, JSON or TOML on `POST /api/v1/apply` and returns YAML from `GET /api/v1/export`; `signing_keys` are refused there, because their files are paths on the server.
- Reload: `rustyrepo reload` validates the configuration, dry-runs the declarations, sends SIGHUP to the daemon (`<data_dir>/daemon.pid`), waits for its report (`<data_dir>/reload-status.json`) and exits with 0 only on success, so it can serve as the refresh command of Puppet; the unit has `ExecReload`. Log, authentication, scheduler and sync settings, `content.directory_listing` and the declarations take effect; `data_dir`, `database`, `master_key` and the listeners' `listen`/`tls` need a restart, which the reload reports as a warning. Sessions, failed-login counters and logins in progress survive a reload.
- Logging (`crates/rr-core/src/logging.rs`): the daemon logs JSON lines by default (`timestamp`, `level`, `message`, `target`, the event's fields, `span`/`spans` with `job_id` and `repo`), or text, to standard output or to `log.file`. The file is reopened on reload; the packages ship `/etc/logrotate.d/rustyrepo` and the unit has `LogsDirectory=rustyrepo`. Commands other than `serve` write text to standard error.
- Sessions: `auth.session_idle` defaults to 8 hours (480 minutes; was 1 hour), `auth.session_lifetime` stays 12 hours; durations accept `min`. `auth.root.session_lifetime` is optional and follows `auth.session_lifetime` unless set (was 15 minutes); the security notes recommend setting it for production.
- Signing keys: `rustyrepo key import NAME FILE [--passphrase-file F]`, `POST /api/v1/keys/import`, the web UI and `signing_keys` in the configuration import existing OpenPGP secret keys, armored or binary. A passphrase unlocks the key once and is not stored; the key is sealed with the master key. Keys that sign with a subkey work. A declared key is never replaced if a key of that name with another fingerprint exists.
- Tests: unit tests of the loader (merge order, ignored files, error locations), of the JSON log and its reconfiguration, and of the import of protected keys with a signing subkey; the E2E test `yaml_directory_declarations_and_reload` in `crates/rustyrepo/tests/daemon.rs` runs the whole flow against a daemon process.
- Documentation: all examples are YAML files for `conf.d` and pass `rustyrepo config check`.

---

## Phase 9 – Colour schemes

Done: three colour schemes ("Fancy" with rusty metal plates, "Boring
bright", "Boring dark"), the font Alte DIN 1451 Mittelschrift, the notice
bar at the bottom of the window.

## Phase 10 – Feedback from the first UI review

Done:

- Strategy `hosted` for repositories of uploaded packages; the repository
  form restricts strategies and fields to what fits earlier choices;
  architectures are chosen from a list or typed; the example publication
  path follows the type.
- Changes made in the web UI or through the API are written to
  `zz-rustyrepo-managed.yaml` in the configuration directory, which is read
  last and replaces whole definitions; deletions of objects declared in
  other files are refused.
- Hosted APT and RPM repositories keep all uploaded versions installable
  (tested with apt against the Compose setup).
- Documentation inside the UI (Markdown viewer, "Documentation" menu, "?"
  links to chapters; a unit test checks that every linked chapter exists).
- Logos of operating systems next to repository and remote names; the
  optional `os` field of a repository.
- Breadcrumbs as part of the headline; footer with source link and credits;
  cards bolted instead of welded.
- `packaging/compose`: Docker Compose project with Traefik (UI and
  repositories on 443/80, Traefik dashboard on 10443); the content listener
  honours `auth.trusted_proxies`.

## Phases 13–17 – Version 0.2.0

Done:

- Phase 13: the guides are folders of chapters with an overview and links
  up, back and forward (also as buttons in the UI); links to the section
  already shown scroll to it; fancy scheme: tabs light up, pages no longer
  show above the top bar, bolted headline plates in the documentation.
- Phase 14: optional OpenAPI listener with Swagger UI built in (no other
  origins); Dependabot for all ecosystems; air-gapped operation documented
  and tested (`tests/airgap/run.sh`: mirroring from removable media with
  signature checks).
- Phase 15: the web UI in English and German (language from the browser or
  chosen; a unit test keeps the catalog complete).
- Phase 16: release monitors (GitHub/GitLab releases and tags, web pages)
  with the actions download-and-publish, GitHub workflow and GitLab
  pipeline; acknowledgeable entries in *Needs attention*.
- Phase 17: findings from testing: the monitor form checks fields when they
  are left, derives pattern and API URLs, searches packages and offers
  asset patterns; *Dry run* instead of *Preview*; tabs as bolted plates.

## Cross-cutting testing strategy

| Level | What | Where |
|---|---|---|
| Unit | parsers, pruning, version compare, filters, pool, signing, RBAC | every crate |
| Property | rpm/dpkg version compare vs reference tools; parse → prune(∅) → parse is the identity; parse → generate → parse round-trip | `proptest` |
| Integration | full syncs against fault-injecting HTTP and rsync test servers, including partial access and auth | `tests/` |
| Compatibility | `dnf` (EL8/9/10, Fedora), `zypper` (Leap), `apt` (Debian 12/13, Ubuntu LTS) in Podman | `compat/`, nightly |
| Semantic diff | `rebuild` vs `createrepo_c`/`apt-ftparchive`; `prune` vs upstream | `compat/` |
| Auth | Keycloak + LDAP containers; role × route matrix; break-glass scenarios | `compat/` |
| Packaging | install/upgrade/remove of `.rpm`/`.deb`; container smoke test | CI |
| Fuzz | all parsers | nightly |
| Soak | real upstreams + vendor repo on the dev VM | VM |

## Main risks

| Risk | Mitigation |
|---|---|
| Pruned metadata subtly inconsistent (dangling `pkgid` in filelists/other, empty advisories, modules referencing removed artefacts) | Prune all linked files from one shared keep-set; invariant checks before publishing; dnf/apt compat tests |
| Expired vendor credentials prune the repo to nothing | `max_inaccessible` safeguard; the previous snapshot stays live; alerting |
| Clients must trust our metadata key instead of the vendor's | Documented client config; public key published per repo; key rotation procedure |
| rsync edge cases (upstream changes mid-run, symlinks, permissions, hard-to-parse errors) | Two-stage fetch, post-verification against metadata, strict flag set, dedicated test daemon |
| LDAP/OIDC diversity (AD nested groups, claim formats) | Configurable mapping; test stack covering the actual directory and IdP in use |
| Auth bugs exposing the admin API | Admin listener on loopback by default; RBAC matrix tests; external review |
| Metadata incompatibilities with dnf/zypper/apt | Semantic diff and real-client tests from phase 1 on |
| Large metadata exhausting memory | Streaming everywhere; memory budget test |
| Licence contamination | `cargo-deny`; rsync/gpg only as external programs |

## Immediate next steps

1. Install the toolchain on the dev VM: rustup (stable, musl targets), `cargo-deny`, `cargo-nextest`, `cargo-deb`, `cargo-generate-rpm`, podman, rsync. Install `createrepo_c`, `dnf`, `dpkg-dev` and `apt-utils` as reference tools.
2. Start phase 0. Workflow: one branch per phase (`phase-N-…`) created from `main`, squash-merged into `main` at the end of the phase, and kept afterwards.
