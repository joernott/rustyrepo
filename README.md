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
```

## Licence

BSD 3-Clause, see [LICENSE](LICENSE).
