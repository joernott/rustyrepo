# Rustyrepo

Rustyrepo mirrors, filters, re-signs and serves **RPM** and **APT**
repositories. It replaces `reposync`, `rsync` scripts and `createrepo_c` with
one tool that has a CLI, a REST API and a web UI.

> Status: early development (RPM, APT, daemon and packages work; login and
> web UI follow). See [docs/concept.md](docs/concept.md) and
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
- **admin** (`[admin] listen`, default `127.0.0.1:8081`): the REST API under
  `/api/v1` (OpenAPI document at `/api/v1/openapi.json`), job logs as
  server-sent events, `/metrics` (Prometheus), `/healthz` and `/readyz`.
  Until LDAP/OIDC login arrives, the API accepts service-account tokens only:

  ```sh
  rustyrepo token create ci                # prints the token once
  export RUSTYREPO_SERVER=http://127.0.0.1:8081 RUSTYREPO_TOKEN=rr_...
  rustyrepo status                         # now goes through the API
  rustyrepo sync --no-wait vendor-el9      # prints the job id
  rustyrepo job log --follow 42
  ```

Repositories with a `schedule = "0 3 * * *"` (cron syntax, local time) are
synced by the scheduler; `[scheduler]` sets the missed-run policy, jitter and
the maintenance window (garbage collection, log retention). Jobs run one per
repository and at most `[sync] max_parallel_jobs` at once; a restart marks
interrupted jobs as failed and leaves published snapshots untouched.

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
docker exec rustyrepo rustyrepo token create admin
```

In the image the master key lives in the volume (`secrets/master.key`); back
the volume up. Build everything locally with `packaging/build-packages.sh` and
test install/upgrade/remove on all distributions with
`packaging/test-packages.sh`.

## Licence

BSD 3-Clause, see [LICENSE](LICENSE).
