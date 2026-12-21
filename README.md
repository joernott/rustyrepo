# Rustyrepo

Rustyrepo mirrors, filters, re-signs and serves **RPM** and **APT**
repositories. It replaces `reposync`, `rsync` scripts and `createrepo_c` with
one tool that has a CLI, a REST API and a web UI.

> Status: early development. See [docs/concept.md](docs/concept.md) and
> [docs/implementation-plan.md](docs/implementation-plan.md).

## Features (planned for 1.0)

- Mirror upstream repositories over HTTP(S), rsync or `file://`, with authentication
- Every sync is an immutable snapshot; publication switches are atomic
- **Prune and re-sign** vendor repositories that list packages you may not download
- Filter repositories (architecture, names, newest N versions) and sign the result
- Host your own packages (`createrepo_c` replacement)
- Scheduler, REST API, web UI with live job logs
- Login via LDAP (Active Directory, Samba AD, OpenLDAP), OIDC, and a break-glass `root` account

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

## Licence

BSD 3-Clause, see [LICENSE](LICENSE).
