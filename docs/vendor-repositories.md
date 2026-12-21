# Vendor repositories

This guide covers the main use case of rustyrepo: a commercial third-party
repository that

- needs a username and password,
- signs its metadata with the vendor's key, and
- lists packages in its index that your subscription does not allow you to
  download (they answer with 401, 403 or 404).

`dnf`, `zypper` and `apt` cannot use such a repository directly, because
they expect every package in the index to be downloadable. rustyrepo downloads what you may
download, writes new metadata for exactly that set, signs it with your key
and serves the result to your clients.

Installation, the configuration directory (`/etc/rustyrepo/conf.d`),
listeners, TLS and backups are covered in the [administration guide](admin-guide.md).
Logins, roles and API tokens are in [auth.md](auth.md), hardening in
[security.md](security.md).

Contents:

1. [Overview](#overview)
2. [Signing key](#signing-key)
3. [Defining the remote](#defining-the-remote)
4. [Strategy prune](#strategy-prune)
5. [Strategy rebuild](#strategy-rebuild)
6. [Checking the result](#checking-the-result)
7. [Publishing](#publishing)
8. [Client configuration](#client-configuration)
9. [Key rotation](#key-rotation)
10. [Troubleshooting](#troubleshooting)

## Overview

The procedure:

```sh
rustyrepo key generate repo-2027 --uid "Example Repo Signing <repo@example.com>"
$EDITOR /etc/rustyrepo/conf.d/60-vendor-x.yaml # remote + repository, see below
rustyrepo reload                               # the daemon creates them (or: rustyrepo apply)
rustyrepo remote test vendor-x                 # credentials and signature
rustyrepo sync vendor-x-el9                    # first snapshot
rustyrepo closure vendor-x-el9 --lookaside rocky9-baseos
rustyrepo key export repo-2027 > repo-2027.asc # for the clients
```

Each repository uses one of three strategies:

| Strategy | Metadata | Use for |
|---|---|---|
| `mirror` (default) | upstream's, byte for byte | repositories you may download completely |
| `prune` | upstream's, filtered to the packages kept, signed by you | one partial-access or filtered upstream |
| `rebuild` | generated from the package headers, optionally signed by you | several upstreams merged, uploads |

With `mirror`, any package that the vendor refuses makes the sync fail. Use
`prune` for a partial-access repository. If the vendor's repository is
fully accessible and you only want your own metadata signature,
`strategy: mirror` with `resign: true` and `signing_key` keeps the
upstream metadata and replaces the signature.

## Signing key

`prune` needs a signing key, and `rebuild` uses one if you set it. Keys
live in the database; secret keys are encrypted with the master key (see
[Secrets](#how-secrets-are-stored)).

```sh
# New key. rsa4096 is the default and works with every client;
# --algo ed25519 is smaller but not supported by older rpm versions.
rustyrepo key generate repo-2027 --uid "Example Repo Signing <repo@example.com>"

# Existing key, e.g. from `gpg --armor --export-secret-keys KEYID`: armored
# or binary ("-" reads stdin). A passphrase is asked for on a terminal or
# read from --passphrase-file. Clients that trust this key need no new one.
rustyrepo key import repo-2027 /etc/rustyrepo/keys/repo-2027.secret.asc

# Key held in a smartcard or HSM: rustyrepo stores only the public key and
# runs the command, which reads data on stdin and writes an armored
# signature. --detach-sign or --clearsign is appended. The command is
# tested once when you add the key.
rustyrepo key add-external repo-2027 \
    --public-key /etc/rustyrepo/keys/repo-2027.pub.asc \
    --command "gpg --batch --local-user 0x1234ABCD5678EF90 --armor"

rustyrepo key list
rustyrepo key export repo-2027 > repo-2027.asc   # armored public key
```

An imported key is stored like a generated one: unlocked once with its
passphrase, then sealed with the master key; the passphrase is not stored.
Keys that sign with a subkey work. The file must be readable by the
`rustyrepo` user (the command switches to it when run as root); delete it
after the import. Existing keys can also be imported in the web UI (Signing
keys, "Import an existing key"), with `POST /api/v1/keys/import`, or
declared in the configuration:

```yaml
# /etc/rustyrepo/conf.d/40-signing-keys.yaml
signing_keys:
  repo-2027:
    secret_key_file: /etc/rustyrepo/keys/repo-2027.secret.asc
    passphrase_file: /etc/rustyrepo/keys/repo-2027.pass     # only for a protected key
```

A declared key is imported when no key of that name exists; a key of that
name with another fingerprint is never replaced. The files then have to stay
in place (mode 0640 `root:rustyrepo`); see the
[admin guide](admin-guide.md#declaring-signing-keys).

`rustyrepo key delete NAME` refuses keys that a repository still uses.
Through the API, `POST /api/v1/keys` generates keys (see [api.md](api.md));
like the CLI, it creates RSA 4096 keys unless `algo` says `ed25519`.

## Defining the remote

Remotes and repositories are declared in a YAML file in the configuration
directory `/etc/rustyrepo/conf.d`. The daemon creates and updates them at
start and on `rustyrepo reload`; `rustyrepo apply --dry-run` shows the
changes first. A file outside the directory can be loaded with
`rustyrepo apply -f FILE`, and the same document can be sent to
`POST /api/v1/apply`.

```yaml
# /etc/rustyrepo/conf.d/60-vendor-x.yaml
remotes:
  vendor-x:
    type: rpm
    url: https://repo.vendor-x.example.com/el9/x86_64/
    auth:
      type: basic
      username: acme
      password_file: /etc/rustyrepo/secrets/vendor-x
    # The vendor's public key: repomd.xml must carry a valid signature by it.
    gpg_keys: [/etc/rustyrepo/keys/vendor-x.asc]
    on_inaccessible: skip
    max_inaccessible: "60%"
    recheck_inaccessible: 7d

repositories:
  vendor-x-el9:
    remotes: [vendor-x]
    strategy: prune
    signing_key: repo-2027
    schedule: "0 3 * * *"
    retention:
      snapshots: 14
    publications:
      - path: vendor-x/el9/latest
        follow: latest
      - path: vendor-x/el9/prod
```

```sh
rustyrepo config check      # validate
rustyrepo apply --dry-run   # create/update/unchanged
rustyrepo reload            # apply in the running daemon
```

Objects declared in the configuration are applied again at every reload and
start, so change them in the file, not in the web UI.

Remote settings relevant for vendor repositories:

| Key | Meaning |
|---|---|
| `url` | Base URL: `https://`, `http://`, `file://`, `rsync://` or `ssh://user@host/path` |
| `mirrors` | Further base URLs with the same content, tried on failure |
| `mirrorlist`, `metalink` | URL of a mirrorlist or metalink document |
| `auth` | `type: basic` with `username` and `password` or `password_file` (HTTP basic or rsync daemon auth), or `type: bearer` with `token` or `token_file`; exactly one of the pair |
| `tls` | `client_cert`, `client_key`, `ca_cert`: PEM files for client-certificate authentication and an extra CA |
| `proxy` | HTTP proxy URL |
| `gpg_keys` | Trusted keys for the metadata signature. If set, a valid signature is required |
| `on_inaccessible` | `fail` (default) or `skip`, see [below](#inaccessible-packages-and-the-skip-list) |
| `max_inaccessible` | Count (`25`) or percentage (`60%`) of inaccessible packages above which the sync fails |
| `recheck_inaccessible` | How long skipped packages are not requested again, default `7d` |
| `downloads`, `bandwidth_limit`, `timeout`, `retries` | Parallel downloads, limit such as `20M`, per-request timeout such as `5m`, retries (default 4) |
| `treeinfo` | `true`: also mirror the installer images listed in `.treeinfo` |
| `suites`, `components`, `architectures`, `sources` | APT remotes only, see [APT](#apt-repositories) |

Durations take the units `s`, `m` (or `min`), `h`, `d` and `w`.

Check the credentials and the signature before the first sync. This fetches
and verifies the top-level metadata without creating a snapshot:

```sh
rustyrepo remote test vendor-x
```

### How secrets are stored

There are two ways to give a password or token:

- **Inline** (`password`, `token`). The value is encrypted with the
  master key (ChaCha20-Poly1305) before it reaches the database; it is
  stored as `rrs1:…`. In a file in `conf.d` the value itself remains
  readable, so this suits values entered in the web UI or sent to the API.
  The master key is the file named by `master_key` in the configuration
  (default `/etc/rustyrepo/master.key`, created with mode 0600 by
  `rustyrepo init`). Back it up separately from the database:
  without it, stored secrets and signing keys cannot be decrypted.
- **File** (`password_file`, `token_file`). Only the path is stored. The
  file is read at every sync by the process that runs it (the daemon's
  user must be able to read it); a trailing newline is ignored. Use this
  when secrets come from a secret manager or configuration management, and
  for everything declared in `conf.d`.

`rustyrepo export`, `rustyrepo remote show`, the web UI and the API show
inline secrets as `<redacted>`. If you apply a file that contains
`password: <redacted>` (for example an edited export), the stored value
is kept; if there is no stored value, `apply` fails rather than storing the
placeholder. To keep plain-text passwords out of the file in version
control, use `password_file`.

More on the master key and file permissions: [security.md](security.md).

## Strategy prune

`prune` takes one remote and no uploads, and needs `signing_key`. A sync:

1. Fetches `repomd.xml` and verifies its signature against `gpg_keys`.
2. Fetches the metadata files and reads the package list from `primary`.
3. Applies the [filters](#filters).
4. Downloads the packages that pass. Every package is checked against the
   size and checksum in the (signed) upstream metadata.
5. Leaves out packages the vendor refuses (with `on_inaccessible: skip`).
6. Rewrites the metadata for exactly the packages kept, signs the new
   `repomd.xml` with your key and creates a snapshot.

If upstream has not changed since the last snapshot, the settings are the same and no
recheck is due, the sync creates no new snapshot. Changing the filters or
the signing key causes a new snapshot at the next sync. `rustyrepo sync --force` builds a
new snapshot in any case.

### What the published metadata contains

| Upstream metadata | In the pruned repository |
|---|---|
| `primary`, `filelists`, `other` (also `filelists_ext`) | Only the records of the packages kept |
| `updateinfo` | Packages not present are removed from each advisory; advisories that are left without packages are dropped |
| `modules` (modulemd) | Artifact lists reduced to the packages present; module streams left without binary packages are dropped |
| `group` / `group_gz` (comps) and other types | Copied unchanged |
| `*_db`, `*_zck`, `prestodelta`, `deltainfo` | Dropped (they describe the unfiltered set) |
| `repodata/repomd.xml.asc`, `repodata/repomd.xml.key` | Your signature and your public key |
| `.treeinfo` and installer images (remote `treeinfo: true`) | Mirrored |

Comps groups are not pruned: a group can name a package that is not in the
repository. Check with `dnf group info GROUP` if clients install groups.

The packages themselves are not modified: they keep the vendor's signature.

### Inaccessible packages and the skip list

A package is *inaccessible* when every mirror answers with HTTP 401, 403,
404 or 410 for it (rsync: "permission denied" or "not found"). Other
errors, such as timeouts and 5xx, are retried and then fail the sync.

| `on_inaccessible` | Effect |
|---|---|
| `fail` (default) | The sync fails and names the first inaccessible package. The previous snapshot stays published. |
| `skip` | The package is left out of the snapshot and its metadata and put on the remote's skip list. |

`max_inaccessible` protects against an upstream or account problem that
makes most packages inaccessible: if more packages are skipped than the
limit (a count, or a percentage of the packages that passed the filters),
the sync fails and the previous snapshot stays published. Without
`max_inaccessible`, any number may be skipped. Choose a value somewhat above
the share that your subscription normally excludes.

The skip list avoids asking for refused packages at every sync:

- A skipped package is not requested again until `recheck_inaccessible`
  has passed (default `7d`), also not with `sync --force`.
- When a recheck is due, the next sync runs even if upstream did not
  change. A package that is accessible again leaves the skip list and
  appears in the new snapshot.
- Entries for packages that upstream no longer lists are removed.
- A package that becomes inaccessible for the first time produces a
  warning: the job ends in state `warning`, and `GET /api/v1/status` shows a
  `newly_inaccessible` entry for 7 days. Packages already on the skip
  list do not warn again.
- If credentials are wrong, `repomd.xml` itself is refused and the sync fails.
  No package is put on the skip list in that case.

Access is checked only for packages that are not yet in the pool. A package
already downloaded earlier (matched by checksum) is reused without a request,
so it stays in the repository if the vendor later refuses it. This is
intended: withdrawn access affects only newer versions, and packages already
licensed and downloaded stay. To enforce the end of a licence, remove the
packages yourself (an `exclude` filter, then `rustyrepo gc` once no snapshot
refers to them) and uninstall the software on the servers where needed.

```sh
rustyrepo remote skips vendor-x     # path, reason (e.g. HTTP 403), first seen, last checked
rustyrepo remote recheck vendor-x   # request all skipped packages at the next sync
rustyrepo sync vendor-x-el9
rustyrepo snapshot diff 42          # added, removed, updated and skipped packages vs. the previous snapshot
```

The same actions are available in the API under `/api/v1/remotes/{name}/skips` and
`/api/v1/remotes/{name}/recheck` (see [api.md](api.md)).

### Filters

Filters are set on the repository and work with `prune` and `rebuild` (not
with `mirror`). Only the packages that pass are downloaded.

```yaml
# /etc/rustyrepo/conf.d/60-vendor-x.yaml
repositories:
  vendor-x-el9:
    remotes: [vendor-x]
    strategy: prune
    signing_key: repo-2027
    filters:
      architectures: [x86_64]
      include: ["vendor-x-*", "libvx*"]
      exclude: ["*-debuginfo", "*-debugsource"]
      keep_newest: 3
```

| Key | Meaning |
|---|---|
| `architectures` | Keep only these architectures; `noarch` (APT: `all`) is always kept |
| `include` | Package name globs to keep (default: all) |
| `exclude` | Package name globs to drop; applied after `include` |
| `keep_newest` | Keep the newest N versions per name and architecture |
| `newer_than`, `older_than` | Drop packages built before / on or after a date (`YYYY-MM-DD`); RPM only, because APT indexes have no build time |

`updateinfo` and `modules` are then pruned to the packages kept, as shown in the
table above.

### APT repositories

`prune` works the same way for APT remotes. The remote needs `suites`;
`components` and `architectures` default to what the upstream `Release`
lists. Set `sources: true` to also mirror source packages (only those of
kept binaries are published).

```yaml
# /etc/rustyrepo/conf.d/61-vendor-x-deb.yaml
remotes:
  vendor-x-deb:
    type: deb
    url: https://apt.vendor-x.example.com/debian/
    suites: [bookworm]
    components: [main]
    architectures: [amd64]
    auth:
      type: basic
      username: acme
      password_file: /etc/rustyrepo/secrets/vendor-x
    gpg_keys: [/etc/rustyrepo/keys/vendor-x.asc]
    on_inaccessible: skip
    max_inaccessible: "60%"

repositories:
  vendor-x-deb:
    remotes: [vendor-x-deb]
    strategy: prune
    signing_key: repo-2027
    publications:
      - path: vendor-x/debian
        follow: latest
```

Differences from RPM:

- `Packages` (and `Sources`) indexes are filtered and regenerated
  (`Packages.gz`, `Packages.xz`). `Release` is rewritten and signed by your key
  as `InRelease` and `Release.gpg`. Your public key is published as
  `archive-key.asc` in the publication root.
- `Contents-*`, `dep11/` (AppStream) and `cnf/` (command-not-found) are left
  out, also from `Release`, because they describe the contents of every
  upstream package. On clients, `apt-file`, software centres and
  `command-not-found` have no data for this repository. `i18n/` translations
  are kept.
- rustyrepo fetches only one compression variant of each index: the best one
  that `Release` lists (`.xz` first), and the next one if that is missing.
- `.deb` files carry no signatures that apt checks, so clients need only your
  key.

## Strategy rebuild

`rebuild` generates `primary`, `filelists` and `other` from the package
headers instead of filtering the upstream files. Use it to

- merge several remotes into one repository,
- add your own packages (`sources: [upload]`), or
- combine both.

```yaml
# /etc/rustyrepo/conf.d/62-vendor-x-combined.yaml
repositories:
  vendor-x-combined:
    remotes: [vendor-x, vendor-x-extras]   # order matters: the first remote wins
    sources: [upload]
    strategy: rebuild
    signing_key: repo-2027
    publications:
      - path: vendor-x/el9-combined
        follow: latest
```

The rules:

- Each remote is processed as for `prune`: filters, `on_inaccessible`,
  `max_inaccessible` and the skip list apply per remote.
- Uploaded packages come first. An upload with the same path as an upstream
  package replaces it, with a warning.
- With several remotes, a package (same NEVRA) already provided by an
  earlier remote in `remotes` is not added again. If two different packages
  have the same path, the later one is stored under `<remote-name>/<path>`.
- `updateinfo` and comps are merged (for advisories, the first advisory ID wins),
  `modules.yaml` documents are concatenated and pruned. Any other metadata
  type is taken from the first remote that has it, with a warning.
- With a single remote, the extra metadata is handled as for `prune`.
- `signing_key` is optional. Without it, `repomd.xml` is unsigned, which clients
  with `repo_gpgcheck=1` refuse.
- A repository without remotes needs `type: rpm` or `type: deb`. For
  APT, the mapping `apt` (`suite`, `component`, `architectures`, `origin`,
  `label`) sets the generated layout (defaults `stable`, `main`, `amd64`).

Uploads:

```sh
rustyrepo upload vendor-x-combined vendor-x-hotfix-1.2.3-1.el9.x86_64.rpm
rustyrepo upload --replace vendor-x-combined vendor-x-hotfix-1.2.3-1.el9.x86_64.rpm  # same name, new content
rustyrepo repo uploads vendor-x-combined
rustyrepo remove vendor-x-combined 'vendor-x-hotfix*'   # path, NEVRA or name glob
```

Each upload or removal regenerates the repository. Set `upload_gpg_keys` on
the repository to require that uploaded packages are signed by one of those
keys. Over the API: `POST /api/v1/repositories/{name}/uploads` (multipart,
see [api.md](api.md)).

## Checking the result

`rustyrepo closure` reports requirements of the repository's packages that
nothing satisfies, like `dnf repoclosure`. It exits with 1 if any are left.
A vendor repository usually builds on a distribution, so pass the
distribution's repositories as lookaside repositories; their latest
snapshots may satisfy requirements:

```sh
rustyrepo closure vendor-x-el9 \
    --lookaside rocky9-baseos --lookaside rocky9-appstream
rustyrepo closure vendor-x-el9 --newest          # only the newest version of each package
rustyrepo closure vendor-x-el9 --snapshot 42     # an older snapshot
```

Lookaside repositories must be repositories managed by rustyrepo with at
least one snapshot (for example `mirror` repositories of the
distribution). An unresolved requirement after a prune usually means that the
package that provides it was excluded by a filter or refused by the vendor.
Check it with `rustyrepo remote skips` and `rustyrepo snapshot diff`.

API: `GET /api/v1/repositories/{name}/closure?lookaside=rocky9-baseos,rocky9-appstream`.

## Publishing

Every sync creates a snapshot. A publication maps a snapshot to a URL path
on the content listener (`content.listen`, see [admin-guide.md](admin-guide.md)):

- `follow: latest`: moves to each new snapshot after a successful sync.
- No `follow`: pinned. It changes only when you publish to it.

```sh
rustyrepo snapshot list vendor-x-el9
rustyrepo snapshot diff 42                                  # what changed
rustyrepo publish vendor-x/el9/prod 42                      # a snapshot ID
rustyrepo publish vendor-x/el9/prod vendor-x/el9/latest     # promote what another publication shows
rustyrepo publication list
```

A publication path must be declared in the repository's `publications`.
`publish` moves an existing publication; it does not create one. To restrict
who may download from a publication, use `access` with the lists `allow`
(networks) and `users`, and `rustyrepo content-user set`. See [security.md](security.md).

The published tree of an RPM publication contains `repodata/repomd.xml`,
`repodata/repomd.xml.asc` (your signature), `repodata/repomd.xml.key` (your
public key), the rewritten metadata files and the packages under their
upstream paths.

## Client configuration

The examples assume the content listener is reachable as
`https://repo.example.com/` and the publication is `vendor-x/el9/prod`.
Distribute your public key (`rustyrepo key export repo-2027`) through a channel
you trust, such as configuration management or a package. It is also published at
`repodata/repomd.xml.key` (RPM) or `archive-key.asc` (APT). Use that URL only
over HTTPS, and only if you trust the server.

### Which signature is checked

| Check | Covers | Signed by |
|---|---|---|
| `repo_gpgcheck=1` | `repomd.xml` and, through its checksums, all metadata | **your** key (rustyrepo rewrote the metadata) |
| `gpgcheck=1` | each `.rpm` file | **the vendor's** key (packages are not modified) |

Clients therefore need both keys. rustyrepo verifies the vendor's metadata
signature (`gpg_keys`) and the checksum of every package it downloads.
It does not re-sign packages. With `rebuild` and uploads, uploaded packages
carry whatever signature they were built with; add those keys too.

### dnf / yum

`/etc/pki/rpm-gpg/` holds the keys: `RPM-GPG-KEY-example-repo` (yours, from
`rustyrepo key export`) and `RPM-GPG-KEY-vendor-x` (the vendor's).

```ini
# /etc/yum.repos.d/vendor-x.repo
[vendor-x]
name=Vendor X for EL9 (via repo.example.com)
baseurl=https://repo.example.com/vendor-x/el9/prod/
enabled=1
repo_gpgcheck=1
gpgcheck=1
gpgkey=file:///etc/pki/rpm-gpg/RPM-GPG-KEY-example-repo file:///etc/pki/rpm-gpg/RPM-GPG-KEY-vendor-x
```

dnf imports keys from `gpgkey` when it first needs them. Non-interactive
runs need `--assumeyes` or the keys imported beforehand
(`rpm --import FILE` for package keys). If the publication requires a content
user, add `username=` and `password=` to the section.

Do not set `repo_gpgcheck=0` to work around a signature error; see
[Troubleshooting](#troubleshooting).

### zypper

```sh
rpm --import /etc/pki/rpm-gpg/RPM-GPG-KEY-example-repo /etc/pki/rpm-gpg/RPM-GPG-KEY-vendor-x
zypper addrepo https://repo.example.com/vendor-x/el9/prod/ vendor-x
zypper refresh vendor-x
```

zypper verifies `repomd.xml.asc` and the package signatures against the
keys imported into the rpm database.

### apt (APT prune repositories)

Copy your public key to `/etc/apt/keyrings/example-repo.asc`; it must be
readable by everyone. apt accepts armored keys in files named `.asc`.

```
# /etc/apt/sources.list.d/vendor-x.sources
Types: deb
URIs: https://repo.example.com/vendor-x/debian
Suites: bookworm
Components: main
Architectures: amd64
Signed-By: /etc/apt/keyrings/example-repo.asc
```

`Suites` and `Components` are those of the remote. If the remote is
limited to some architectures, list them in `Architectures`; otherwise apt
on a multi-arch host also asks for indexes of its other architectures. One-line format equivalent:
`deb [signed-by=/etc/apt/keyrings/example-repo.asc] https://repo.example.com/vendor-x/debian bookworm main`.

For publications that require a content user, put the credentials in
`/etc/apt/auth.conf.d/` rather than in the URL.

## Key rotation

Clients reject metadata signed by a key they do not trust. Rotate in this
order:

1. Create the new key and export it:
   ```sh
   rustyrepo key generate repo-2028 --uid "Example Repo Signing 2028 <repo@example.com>"
   rustyrepo key export repo-2028 > RPM-GPG-KEY-example-repo-2028
   ```
2. Roll out the new key to all clients **in addition to** the old one:
   - dnf: add it to `gpgkey=` (several URLs separated by spaces);
   - zypper: `rpm --import` it;
   - apt: list both files in `Signed-By:` (whitespace-separated in
     `.sources` files).
3. Switch the repositories to the new key and sync. The signing key is part of
   the repository settings, so the sync builds a new snapshot even if
   upstream did not change:
   ```sh
   # /etc/rustyrepo/conf.d/60-vendor-x.yaml: signing_key: repo-2028
   rustyrepo reload
   rustyrepo sync vendor-x-el9
   ```
   `follow: latest` publications switch with this sync. Pinned
   publications keep serving the snapshot signed with the old key until you
   promote a new snapshot (`rustyrepo publish vendor-x/el9/prod vendor-x/el9/latest`).
4. When no publication serves a snapshot signed with the old key any more, remove the
   old key from the clients, then delete it:
   `rustyrepo key delete repo-2027` (refused while a repository still uses it).

To rotate the vendor's key (their new `repomd.xml` signature), add the
new vendor key to the remote's `gpg_keys` before the vendor switches, and
add it to the clients' `gpgkey=` for package signatures.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Sync fails: `N packages are not accessible … set `on_inaccessible: skip` …` | The remote has the default `on_inaccessible: fail`. Set `skip` for partial-access upstreams. |
| Sync fails: `… more than max_inaccessible …; keeping the previous snapshot` | More packages refused than allowed. Check the subscription or credentials, then raise the limit or wait. |
| Sync fails with 401 on `repomd.xml` | Wrong credentials. `rustyrepo remote test NAME` reproduces it without a snapshot. |
| `repomd.xml is not signed … but gpg_keys are configured` / signature error | The vendor's key changed or is wrong: compare with `gpg --show-keys`. |
| `strategy prune needs signing_key` / `key generate` hint on apply | Create the key first (`rustyrepo key generate`), import it (`rustyrepo key import`) or declare it under `signing_keys`. |
| dnf: `repomd.xml GPG signature verification error` | Your key is missing from `gpgkey=`, or the publication was signed with a newer key (see [Key rotation](#key-rotation)). |
| dnf: package signature error on install | The vendor's key is missing from `gpgkey=`. |
| apt: `NO_PUBKEY` / `The following signatures couldn't be verified` | `Signed-By` does not point at your exported key. |
| A package is missing that the vendor lists | `rustyrepo remote skips NAME`; filters (`rustyrepo repo show NAME`); `rustyrepo snapshot diff ID`. |

Job logs: `rustyrepo job list --repo NAME`, `rustyrepo job log ID`.
