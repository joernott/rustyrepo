# Migrating to Rustyrepo

This guide maps existing setups built on `dnf reposync`, `createrepo_c`,
`debmirror`, `apt-mirror` and rsync cron scripts to Rustyrepo, and describes
how to take over existing trees, run old and new side by side, and switch
clients. Installation, configuration keys and operations are described in
the [administration guide](admin-guide.md).

Contents:

1. [Approach](#1-approach)
2. [From dnf reposync](#2-from-dnf-reposync)
3. [From createrepo_c](#3-from-createrepo_c)
4. [From debmirror](#4-from-debmirror)
5. [From apt-mirror](#5-from-apt-mirror)
6. [From rsync cron scripts](#6-from-rsync-cron-scripts)
7. [Importing existing trees](#7-importing-existing-trees)
8. [Running side by side](#8-running-side-by-side)
9. [Switching clients](#9-switching-clients)
10. [Decommissioning](#10-decommissioning)

## 1. Approach

What changes compared with script-based mirrors:

- **One remote per repository.** A remote's `url` is the root of one
  repository: the directory that contains `repodata/` (RPM), or the archive
  root that contains `dists/` (APT; several suites can share one remote).
  Rustyrepo fetches what the metadata references, not whole directory trees.
  Files outside the repository metadata (ISO images, `README`s, other
  repositories in the same tree) are not copied; installer images listed in
  `.treeinfo` can be included with `treeinfo: true`.
- **Snapshots and atomic publication.** Clients never see a half-updated
  tree. Old states remain available as snapshots for rollback.
- **No separate metadata step.** Mirrors keep the upstream metadata
  byte-identical; filtered repositories (`prune`) and generated ones
  (`rebuild`) get new metadata signed with your key. Running `createrepo_c`
  after a sync is not needed.
- **Built-in scheduling, locking and cleanup.** `schedule` replaces cron
  entries, per-repository locks replace `flock` wrappers, and garbage
  collection replaces `--delete`/cleanup scripts.

Recommended order:

1. Install Rustyrepo on the new or existing host ([admin guide,
   section 2](admin-guide.md#2-installation)).
2. Translate the existing jobs into declarations of remotes and
   repositories (sections 2 to 6), with publication paths that match the old
   URL layout. Put them into YAML files in `/etc/rustyrepo/conf.d`, for
   example one file per repository; the daemon applies them at start and on
   `rustyrepo reload` ([admin guide,
   section 6](admin-guide.md#6-remotes-repositories-and-signing-keys)).
3. Optionally import the existing trees, so the first sync does not download
   everything again (section 7).
4. Sync, compare with the old mirror, test with a few clients (section 8).
5. Switch clients or the DNS name (section 9), then retire the old jobs
   (section 10).

Throughout this guide a signing key named `repo` is assumed where one is
needed. If the old mirror already signs metadata with a key that clients
trust (for example a `gpg --detach-sign` step after `createrepo_c`, or a
re-signing script), import that key: the fingerprint stays the same, and
clients need no new key.

```sh
# the key the old setup signs with: clients keep their trust
install -d -o root -g rustyrepo -m 0750 /etc/rustyrepo/keys
gpg --armor --export-secret-keys ABCD1234 > /etc/rustyrepo/keys/repo.asc
chown root:rustyrepo /etc/rustyrepo/keys/repo.asc && chmod 0640 /etc/rustyrepo/keys/repo.asc
rustyrepo key import repo /etc/rustyrepo/keys/repo.asc    # asks for the passphrase, or --passphrase-file
shred -u /etc/rustyrepo/keys/repo.asc

# or a new key
rustyrepo key generate repo --uid "Example Repo Signing <repo@example.com>"
```

Keys with a passphrase and keys that sign with a subkey (the usual `gpg`
layout) can be imported; the key is then stored in the database, sealed with
the master key, and the passphrase is no longer needed. The key can also be
declared in the configuration (`signing_keys`), which suits configuration
management. See the
[admin guide](admin-guide.md#importing-an-existing-key) and
[security.md](security.md#signing-keys).

## 2. From dnf reposync

A typical job:

```sh
dnf reposync --repoid=epel --arch=x86_64 --arch=noarch --newest-only \
    --download-metadata --delete --norepopath -p /srv/mirror/epel/9/x86_64
```

with the repository defined in `/etc/yum.repos.d/epel.repo`. Mapping:

| reposync / `.repo` setting | Rustyrepo |
|---|---|
| `baseurl=` | `url` of the remote (expand `$releasever` and `$basearch` yourself; Rustyrepo does not substitute dnf variables) |
| `mirrorlist=` | `mirrorlist` (`url` is still required; it is tried first, the list entries are fallbacks) |
| `metalink=` | `metalink` (same) |
| `username=`/`password=` | `auth` with `type: basic`, `username` and `password_file` |
| `sslclientcert=`/`sslclientkey=`/`sslcacert=` (e.g. RHEL CDN entitlements) | `tls` with `client_cert`, `client_key` and `ca_cert` |
| `proxy=` | `proxy` |
| `gpgkey=` + `repo_gpgcheck=1` | `gpg_keys: [/etc/pki/rpm-gpg/...]`: the `repomd.xml` signature must be valid |
| `--gpgcheck` (package signatures) | Not done by Rustyrepo; packages are verified against the checksums in the signed metadata. Clients keep `gpgcheck=1`. |
| `max_parallel_downloads=` | `downloads` |
| `throttle=` | `bandwidth_limit` (bytes per second, e.g. `20M`) |
| `timeout=`, `retries=` | `timeout` (e.g. `5m`), `retries` |
| `excludepkgs=`/`includepkgs=` | `filters` with `exclude` and `include` lists, and `strategy: prune` |
| `--arch` | `filters.architectures: [x86_64]` with `strategy: prune` (`noarch` is always kept) |
| `--newest-only` | `filters.keep_newest: 1` with `strategy: prune` |
| `--download-metadata` | Default: strategy `mirror` keeps the upstream metadata, including updateinfo, comps and modules. |
| `--downloadcomps` | Included in `mirror`; `prune` keeps comps as well. |
| `--delete` | Automatic: each snapshot contains exactly the current upstream state; `gc` removes unused files. |
| `-p`/`--download-path`, `--norepopath` | Publication `path`, e.g. `epel/9/x86_64` |
| `--source` | Source repositories are separate upstream repositories: add another remote for the `SRPMS` URL. |
| `--remote-time` | Not needed; clients use metadata checksums, and the content listener sends `ETag`/`Last-Modified`. |
| cron entry | `schedule: "0 3 * * *"` (needs the daemon) |
| `createrepo_c --update` after reposync | Not needed: `prune` rewrites and signs the metadata. |

The example above as Rustyrepo configuration:

```yaml
# /etc/rustyrepo/conf.d/60-epel9.yaml
remotes:
  epel9:
    type: rpm
    url: https://dl.fedoraproject.org/pub/epel/9/Everything/x86_64/
    metalink: https://mirrors.fedoraproject.org/metalink?repo=epel-9&arch=x86_64
    gpg_keys: [/etc/pki/rpm-gpg/RPM-GPG-KEY-EPEL-9]

repositories:
  epel9:
    remotes: [epel9]
    strategy: prune
    signing_key: repo
    filters:
      architectures: [x86_64]
      keep_newest: 1
    schedule: "0 3 * * *"
    publications:
      - path: epel/9/x86_64
        follow: latest
```

```sh
rustyrepo config check          # validates all files in conf.d
rustyrepo apply --dry-run       # what would be created or updated
rustyrepo reload                # the running daemon applies it (or: rustyrepo apply)
```

Without filters, use the default strategy `mirror`, which keeps the upstream
metadata and signature: clients need no new key. With `prune`, the metadata
is signed with your key; see [section 9](#9-switching-clients).

A vendor repository whose metadata lists packages your subscription may not
download (reposync fails or leaves holes) needs `strategy: prune` with
`on_inaccessible: skip`; see [vendor-repositories.md](vendor-repositories.md).

## 3. From createrepo_c

### Offline drop-in: `rustyrepo createrepo`

`rustyrepo createrepo` generates rpm-md metadata for a directory of
packages, like `createrepo_c`, with semantically identical output. It needs
no configuration file, database or daemon, and runs as the calling user.

```sh
createrepo_c --update --workers 8 -g comps.xml /srv/repo
# becomes
rustyrepo createrepo --update --workers 8 -g comps.xml /srv/repo
```

| createrepo_c option | `rustyrepo createrepo` |
|---|---|
| `--update` | `--update`: reuses packages with the same path, size and mtime. The cache is `repodata/.rustyrepo-cache.zst`; existing createrepo_c metadata is not used as a cache, so the first `--update` run reads all packages. |
| `--compress-type` | `--compress-type gz` (default), `xz`, `zstd` or `bz2` |
| `-g`/`--groupfile` | `-g`/`--groupfile` |
| `--keep-all-metadata` | `--keep-all-metadata`: keeps updateinfo, modules and other types from the existing `repodata` |
| `--workers` | `--workers` (default: number of CPUs) |
| `--revision` | `--revision` (default: current time) |
| `--no-database` | Always: sqlite databases are never generated (dnf and zypper use the XML metadata). |
| `--zck` | Not supported (no zchunk metadata). |
| `-c`/`--cachedir` | Not supported. Note that `-c` is `--config` in Rustyrepo; drop it from old command lines. |
| `-o`/`--outputdir`, `--baseurl`, `--pkglist`, `--excludes`, `--checksum`, `--deltas`, `--retain-old-md` and others | Not supported. |

Behaviour:

- All `.rpm` files below the directory are included; `repodata` and hidden
  directories are skipped.
- File names in `repodata/` carry the checksum (like createrepo_c's
  default `--unique-md-filenames`); package checksums are SHA-256.
- The new `repodata` is written next to the old one and swapped in by
  renaming.
- The exit code is non-zero if a package could not be read; such packages
  are listed and left out.
- Metadata is not signed. Keep your signing step, for example
  `gpg --detach-sign --armor repodata/repomd.xml`, or move to an upload
  repository (below) and import the same key, so clients keep their trust.

### Managed alternative: an upload repository

Instead of a directory plus `createrepo_c` plus `gpg`, a `rebuild`
repository with uploads keeps every state as a snapshot, signs the metadata
and publishes atomically:

```yaml
# /etc/rustyrepo/conf.d/60-internal-el9.yaml
repositories:
  internal-el9:
    type: rpm
    strategy: rebuild
    sources: [upload]
    signing_key: repo
    upload_gpg_keys: [/etc/rustyrepo/keys/build-signing.asc]   # optional: require signed packages
    publications:
      - path: internal/el9
        follow: latest
```

```sh
rustyrepo upload internal-el9 /srv/repo/*.rpm          # initial load from the old directory
rustyrepo upload internal-el9 ./build/foo-1.2-1.el9.x86_64.rpm   # from CI, e.g. with --server and a token
rustyrepo remove internal-el9 'foo-1.0-*'
```

`modifyrepo_c` steps (adding updateinfo) have no direct equivalent for
upload repositories. An RPM `rebuild` repository can also combine remotes and
uploads; updateinfo, comps and modules of the remotes are merged.

## 4. From debmirror

A typical job:

```sh
debmirror --host=deb.debian.org --root=debian --method=https \
    --dist=bookworm,bookworm-updates --section=main,contrib --arch=amd64 \
    --nosource --keyring=/usr/share/keyrings/debian-archive-keyring.gpg \
    /srv/mirror/debian
```

| debmirror option | Rustyrepo |
|---|---|
| `--host`, `--root`, `--method=http\|https` | `url: https://deb.debian.org/debian/` |
| `--method=rsync` | `url: rsync://ftp.de.debian.org/debian/` |
| `--method=ftp` | Not supported; use HTTP(S) or rsync. |
| `--dist` | `suites: [bookworm, bookworm-updates]` |
| `--section` | `components: [main, contrib]` (default: all in `Release`) |
| `--arch` | `architectures: [amd64]` (default: all in `Release`; `all` is always included) |
| `--source` / `--nosource` | `sources: true` / `false` (default `false`) |
| `--keyring` | `gpg_keys: [/usr/share/keyrings/debian-archive-keyring.gpg]` |
| `--ignore-release-gpg`, `--no-check-gpg` | Leave `gpg_keys` empty (not recommended). |
| `--user`, `--passwd` | `auth` with `type: basic`, ... |
| `--proxy` | `proxy` |
| `--timeout` | `timeout` |
| `--exclude`, `--include` (regular expressions on paths) | `filters` with `include` and `exclude` lists (globs on package names), `strategy: prune` and a `signing_key`. The indices are rewritten for the kept packages and re-signed. |
| `--postcleanup`, `--cleanup` | Automatic (snapshots and `gc`). |
| `--rsync-extra=trace` | Not needed; no `project/trace` files are mirrored. |
| mirror directory | Publication `path`, e.g. `debian` |

```yaml
# /etc/rustyrepo/conf.d/60-debian.yaml
remotes:
  debian:
    type: deb
    url: https://deb.debian.org/debian/
    suites: [bookworm, bookworm-updates]
    components: [main, contrib]
    architectures: [amd64]
    gpg_keys: [/usr/share/keyrings/debian-archive-keyring.gpg]

repositories:
  debian:
    remotes: [debian]
    schedule: "0 4 * * *"
    publications:
      - path: debian
        follow: latest
```

Security updates come from another archive (`security.debian.org`, suite
`bookworm-security`): add a second remote and repository with its own
publication path, e.g. `debian-security`.

Unlike `debmirror --exclude`, which leaves the upstream indices untouched (so
they list packages that are not on the mirror), `prune` rewrites the indices
and signs them with your key. Clients then need your key
([section 9](#9-switching-clients)). `prune` also leaves out `Contents`,
`dep11` and `cnf` indices.

## 5. From apt-mirror

A typical `/etc/apt/mirror.list`:

```
set base_path    /var/spool/apt-mirror
set nthreads     20
set limit_rate   10m
deb http://archive.ubuntu.com/ubuntu noble noble-updates main universe
deb-src http://archive.ubuntu.com/ubuntu noble main
deb [arch=arm64] http://ports.ubuntu.com/ubuntu-ports noble main
clean http://archive.ubuntu.com/ubuntu
```

| apt-mirror setting | Rustyrepo |
|---|---|
| `deb URL suite... component...` | One remote per URL: `url`, `suites`, `components`. Lines with the same URL and components can be combined into one remote with several suites. |
| `deb [arch=...]` | `architectures` (apt-mirror defaults to the host architecture; Rustyrepo to all architectures in `Release`) |
| `deb-src` | `sources: true` on the remote |
| `set nthreads` | `downloads` on the remote, or `sync.downloads_per_sync` |
| `set limit_rate` | `bandwidth_limit` (shared by all downloads of the remote's sync) |
| `set base_path`, `mirror_path` | `data_dir` and publication `path` |
| `clean` + `clean.sh` | Automatic (snapshots and `gc`) |
| `postmirror.sh` | No hook; run follow-up steps from your scheduler after `rustyrepo sync`, or watch the job state through the [API](api.md). |
| cron entry | `schedule` |

```yaml
# /etc/rustyrepo/conf.d/60-ubuntu.yaml
remotes:
  ubuntu:
    type: deb
    url: http://archive.ubuntu.com/ubuntu/
    suites: [noble, noble-updates]
    components: [main, universe]
    architectures: [amd64]
    sources: true
    bandwidth_limit: 10M
    gpg_keys: [/usr/share/keyrings/ubuntu-archive-keyring.gpg]

  ubuntu-ports:
    type: deb
    url: http://ports.ubuntu.com/ubuntu-ports/
    suites: [noble]
    components: [main]
    architectures: [arm64]
    gpg_keys: [/usr/share/keyrings/ubuntu-archive-keyring.gpg]

repositories:
  ubuntu:
    remotes: [ubuntu]
    schedule: "0 1 * * *"
    publications:
      - path: ubuntu
        follow: latest

  ubuntu-ports:
    remotes: [ubuntu-ports]
    schedule: "0 1 * * *"
    publications:
      - path: ubuntu-ports
        follow: latest
```

apt-mirror's `deb-src` line above names fewer suites than the `deb` line. A
remote has one list of suites for binaries and sources; if you need
different sets, use two remotes.

## 6. From rsync cron scripts

A typical script:

```sh
#!/bin/sh
exec 9>/run/lock/mirror-rocky.lock; flock -n 9 || exit 0
rsync -avSH --delete --bwlimit=20000 \
    rsync://mirror.example.org/rocky/9/BaseOS/x86_64/os/ /srv/mirror/rocky/9/BaseOS/x86_64/os/
```

| Script element | Rustyrepo |
|---|---|
| `rsync://host/module/path/` | `url: rsync://host/module/path/`, one remote per repository root |
| rsync over SSH (`user@host:/path`, `-e "ssh -i key"`) | `url: ssh://user@host/path/`, `ssh_key`, optionally `ssh_known_hosts` (default: pin the host key on first use) |
| `RSYNC_PASSWORD`, `--password-file` | `auth` with `type: basic`, `username` and `password_file` |
| `--bwlimit` | `bandwidth_limit` |
| `--delete`, `--delete-after`, `--delay-updates` | Automatic: snapshots are complete before they are published. |
| `flock` | Built in: one sync per repository, across CLI and daemon. |
| `--exclude` patterns | `filters` with `strategy: prune` (package names, not paths) |
| several repositories in one rsync call | One remote and repository each |
| ISO images, other files | Not mirrored; `treeinfo: true` mirrors the installer images listed in `.treeinfo`. Keep a separate rsync job for anything else. |
| A tree updated by another tool | `url: file:///srv/incoming/repo/` |
| cron entry | `schedule` |

```yaml
# /etc/rustyrepo/conf.d/60-rocky9-baseos.yaml
remotes:
  rocky9-baseos:
    type: rpm
    url: rsync://mirror.example.org/rocky/9/BaseOS/x86_64/os/
    gpg_keys: [/etc/pki/rpm-gpg/RPM-GPG-KEY-Rocky-9]
    bandwidth_limit: 20M
    treeinfo: true

repositories:
  rocky9-baseos:
    remotes: [rocky9-baseos]
    schedule: "0 2 * * *"
    publications:
      - path: rocky/9/BaseOS/x86_64/os
        follow: latest
```

rsync remotes first fetch the metadata, then exactly the files it lists
(`--files-from`) into a staging directory below `data_dir/staging/`, which
is kept between runs so that rsync's quick check and delta transfer work.
`rsync` must be installed (`sync.rsync_binary`).

## 7. Importing existing trees

`rustyrepo import` adds all regular files below a directory to the pool, so
the next sync finds them by checksum instead of downloading them:

```sh
rustyrepo apply                       # the declarations in conf.d (or: rustyrepo reload)
rustyrepo import /srv/mirror/rocky/9/BaseOS/x86_64/os
rustyrepo sync rocky9-baseos          # right away, see below
```

- Files are matched by SHA-256 and SHA-1 checksums, which covers the usual
  RPM and APT metadata. Files whose upstream metadata uses other checksum
  types are downloaded again.
- By default files are copied. `--link` hardlinks them instead (no extra
  space, same file system as `data_dir` required, otherwise it falls back to
  copying). The linked files become read-only, because they share the inode
  with the pool. **Stop all tools that write to the old tree before you use
  `--link`**: a tool that modifies a file in place would change the pool
  blob.
- Imported files that no snapshot references are removed by garbage
  collection after the one-hour grace period (counted from the import, also
  for `--link`). Run the syncs directly after the import.
- Import repeatedly and in parallel with the daemon is fine; it only waits
  while `gc` runs.
- `rustyrepo usage` before and after the sync shows how much of the import
  was used (`referenced` vs. `unreferenced`).

For a `createrepo_c`-managed directory of your own packages, use
`rustyrepo upload` instead (section 3).

## 8. Running side by side

Rustyrepo does not touch the old trees, so old and new can run in parallel
until you trust the new setup.

- Run Rustyrepo on the same host or another host. Its content listener
  defaults to port 8080; set `content.listen` if that port is in use.
- Choose publication paths that equal the old URL paths below the document
  root. The switch is then a change of host name or port only.
- Compare the result with the old tree:

  ```sh
  rustyrepo snapshot list rocky9-baseos
  rustyrepo snapshot show 12 --files
  rustyrepo closure epel9 -l rocky9-baseos -l rocky9-appstream
  ```

- Test with a client before switching:

  ```sh
  dnf --repofrompath=test,http://newmirror:8080/rocky/9/BaseOS/x86_64/os/ \
      --repo=test makecache
  ```

  For APT, use a test container with a `sources.list` entry for the new
  mirror and run `apt-get update`.
- Keep the old cron jobs running until the switch; afterwards disable them,
  so two tools do not compete for upstream bandwidth.

## 9. Switching clients

### URL

Options, from least to most client work:

1. **Same name and paths**: move the DNS name of the old mirror to
   Rustyrepo, with publication paths equal to the old paths. Let the content
   listener listen on port 80 (requires `CAP_NET_BIND_SERVICE`, see the
   [admin guide](admin-guide.md#the-systemd-unit)) or put a reverse proxy in
   front that forwards to `127.0.0.1:8080`.
2. **Existing web server**: serve `<data_dir>/public` with the web server
   that served the old tree. It must follow symbolic links (publications are
   symlinks into `<data_dir>/trees`) and be able to read the files (add its
   user to the `rustyrepo` group). Publication `access` rules are then not
   enforced; the web server's own rules apply.
3. **New URL**: change `baseurl` or `URIs` on the clients through your
   configuration management.

### Keys

| Strategy | Metadata signed by | Client change |
|---|---|---|
| `mirror` | upstream | None besides the URL. |
| `mirror` with `resign: true`, `prune`, `rebuild` | your key | Trust your key for the metadata. None if you imported the key the old mirror signed with. |

RPM clients keep the vendor key for packages and add your key for the
metadata, which every signed publication contains as
`repodata/repomd.xml.key`:

```ini
[epel]
name=EPEL 9 (internal mirror)
baseurl=https://mirror.example.com/epel/9/x86_64/
repo_gpgcheck=1
gpgcheck=1
gpgkey=https://mirror.example.com/epel/9/x86_64/repodata/repomd.xml.key
       file:///etc/pki/rpm-gpg/RPM-GPG-KEY-EPEL-9
```

APT clients trust your key with `Signed-By`; signed publications contain it
as `archive-key.asc`:

```
Types: deb
URIs: https://mirror.example.com/debian/
Suites: bookworm bookworm-updates
Components: main contrib
Signed-By: /etc/apt/keyrings/rustyrepo.asc
```

Distribute the key file (`rustyrepo key export repo`) with your
configuration management rather than downloading it over plain HTTP on each
client. Details for vendor repositories: [vendor-repositories.md](vendor-repositories.md).

### Pinned publications

Staged rollouts that used to copy or hardlink trees (`testing` to
`production`) map to two publications of one repository: one with
`follow: latest`, one pinned and promoted:

```sh
rustyrepo publish rocky/9/BaseOS/x86_64/prod rocky/9/BaseOS/x86_64/os
```

## 10. Decommissioning

1. Disable the old cron jobs and timers once all clients use the new
   mirror.
2. Keep the old tree until you are sure no client uses it (check the old
   web server's access log).
3. Delete the old tree. Files imported with `--link` stay in the pool, which
   holds its own link to them.
4. Remove `createrepo_c`, `debmirror` or `apt-mirror` packages if nothing
   else uses them.
