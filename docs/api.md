# REST API

The admin listener (`admin.listen` in the configuration, default
`127.0.0.1:8081`) serves the REST API under `/api/v1`, the web UI under
`/ui/`, and `/healthz`, `/readyz` and `/metrics`. The web UI and
`rustyrepo --server URL …` use the same API.

The machine-readable reference is the OpenAPI 3.1 document. The daemon
serves it without authentication:

```sh
curl -s http://127.0.0.1:8081/api/v1/openapi.json
```

Its source is `crates/rr-web/openapi.json`. A unit test keeps it in step with the
route table in `crates/rr-web/src/api.rs`.

Contents: [Authentication](#authentication) ·
[Roles](#roles) · [Requests and responses](#requests-and-responses) ·
[Jobs](#jobs) · [Endpoints](#endpoints) · [Examples](#examples)

Listener configuration and TLS are covered in [admin-guide.md](admin-guide.md),
logins, roles and tokens in detail in [auth.md](auth.md), and exposing the
admin listener in [security.md](security.md).

## Authentication

Every endpoint except the ones marked *public* needs credentials:

- **Bearer token**: `Authorization: Bearer rr_…`. Tokens are service-account
  tokens (`rustyrepo token create`, `POST /api/v1/tokens`) or personal
  tokens of LDAP/OIDC users (`rustyrepo login`, `POST /api/v1/auth/tokens`).
  A token is shown once when created; only its hash is stored.
- **Session cookie** `rr_session`, set by `POST /api/v1/auth/login` or the
  OIDC login. Requests that change state (anything but `GET`, `HEAD`,
  `OPTIONS`) must also send the header `X-CSRF-Token` with the `csrf` value
  from the login response or `GET /api/v1/auth/me`. Sessions are meant for the web
  UI; use tokens for scripts.

A missing or invalid credential gives `401` with
`WWW-Authenticate: Bearer realm="rustyrepo"`.

The CLI reads the token from `RUSTYREPO_TOKEN` when `--server` (or
`RUSTYREPO_SERVER`) is set, or uses the personal token stored by
`rustyrepo login`.

### Repository-scoped tokens

A service token created with `--repo` (API: `"repositories": [...]`) may
call only

- endpoints under `/api/v1/repositories/{name}` for those repositories,
- `/api/v1/snapshots/{id}…` and `/api/v1/jobs/{id}…` for snapshots and jobs
  of those repositories, and
- `GET /api/v1/status`, `GET /api/v1/openapi.json`, `GET /api/v1/auth/me`.

Everything else returns `403` ("the token is limited to other repositories"),
including the lists `GET /api/v1/repositories` and `GET /api/v1/jobs` and
publishing (`PUT /api/v1/publications/{path}`). `GET /api/v1/status` shows such
tokens only the counters, without disk space and warnings.

## Roles

Roles are ordered: `viewer` < `operator` < `admin`. An endpoint needs at least the
role in the table below; the OpenAPI document gives it as `x-required-role`. The
other access levels are:

| Level | Who |
|---|---|
| `public` | anyone, also without credentials |
| `authenticated` | any valid token or session |
| `personal` | LDAP and OIDC users (their own tokens); not `root`, not service tokens |

In short: viewers read; operators sync, upload, publish (promote), cancel
jobs and run maintenance; admins change the configuration (`apply`), delete
things, unpublish, manage keys, tokens, content users and sessions, and read
the audit log. How users get a role is described in [auth.md](auth.md).

## Requests and responses

- Request and response bodies are JSON unless stated otherwise. Exceptions:
  `POST /api/v1/apply` takes YAML (`application/yaml`), JSON
  (`application/json`) or TOML (any other content type), see
  [below](#apply-declarations-and-export-them);
  `GET /api/v1/export` returns `application/yaml`, or `application/toml`
  with `?format=toml`; `GET /api/v1/keys/{name}` returns
  `application/pgp-keys`; the job log is `text/plain`; uploads are
  `multipart/form-data`.
- Timestamps (`created_at`, `finished_at`, `expires_at`, …) are Unix
  seconds.
- Durations (`expires_in`) use `s`, `m`, `h`, `d`, `w`, e.g. `90d`.
- Secrets in remotes are returned as `<redacted>`.
- Publication paths contain slashes and are used as is:
  `PUT /api/v1/publications/vendor-x/el9/prod`.

**Errors** have a JSON body `{"error": "message"}`:

| Status | When |
|---|---|
| 400 | invalid input or configuration (e.g. `apply` validation, unknown job state) |
| 401 | no or invalid credentials, expired session |
| 403 | role too low, missing or wrong CSRF token, token scope, `root` from a disallowed address |
| 404 | remote, repository, snapshot, job, key … not found |
| 409 | conflict: repository locked by a running job, snapshot still published, job already finished |
| 429 | too many failed logins (`Retry-After`) |
| 500 | internal error |
| 503 | the LDAP server needed to check a personal token is unavailable |

**No pagination.** Lists are returned whole, except:

| Endpoint | Query parameters |
|---|---|
| `GET /api/v1/jobs` | `repository` (name), `state` (`queued`, `running`, `succeeded`, `warning`, `failed`, `cancelled`), `limit` (default 100, 1–1000); newest first |
| `GET /api/v1/audit` | `limit` (default 100, 1–10000), `action` (prefix, e.g. `root.`), `actor` (exact); newest first |
| `GET /api/v1/snapshots/{id}` | `files=true` adds the file list |
| `GET /api/v1/snapshots/{id}/diff` | `base` (default: the previous snapshot) |
| `GET /api/v1/repositories/{name}/closure` | `lookaside` (comma-separated repository names), `snapshot`, `newest=true` |

## Jobs

Long-running work runs as jobs in the daemon's job runner:

| Request | Job kind |
|---|---|
| `POST /api/v1/repositories/{name}/sync` (body optional: `{"force": true}`) | `sync` |
| `POST /api/v1/repositories/{name}/uploads` | `upload` |
| `POST /api/v1/repositories/{name}/uploads/remove` | `remove` |
| `POST /api/v1/maintenance/gc` (body optional: `{"dry_run": true}`) | `gc` |
| `POST /api/v1/maintenance/verify` | `verify` |

These return `202 Accepted` with `{"job": ID}` immediately. If a sync of
the same repository is already queued, that job's ID is returned instead
of a new one (a forced sync reuses only a queued forced sync).

A job (`GET /api/v1/jobs/{id}`) has `id`, `kind`, `repository`,
`repository_id`, `state`, `requested_by`, `params`, `stats`, `error`,
`created_at`, `started_at` and `finished_at`. States:

| State | Final | Meaning |
|---|---|---|
| `queued` | no | waiting for a free slot (`sync.max_parallel_jobs`) |
| `running` | no | |
| `succeeded` | yes | |
| `warning` | yes | done, with warnings in `stats.warnings` (e.g. newly inaccessible packages) |
| `failed` | yes | `error` holds the reason; for syncs the previous snapshot stays published |
| `cancelled` | yes | `POST /api/v1/jobs/{id}/cancel` |

For `sync` jobs, `stats` is the sync report: `changed`, `snapshot_id`,
`packages`, `files`, `total_bytes`, `downloaded_files`, `downloaded_bytes`,
`reused_files`, `retries`, `skipped` (inaccessible packages), `warnings`,
`signature` (upstream signer), `published` (publication paths moved) and
`duration_secs`.

Following a job:

- **Poll** `GET /api/v1/jobs/{id}` until `state` is final.
- **Log**: `GET /api/v1/jobs/{id}/log?offset=N` returns whole lines from byte
  `N`; the `X-Log-Offset` response header is the offset for the next request.
- **Server-sent events**: `GET /api/v1/jobs/{id}/events` streams a `log` event per
  line and ends with an `end` event whose data is the job record.

`rustyrepo --server URL sync REPO` waits for the job in this way
(`--no-wait` only queues it); `rustyrepo --server URL job log --follow ID`
follows a log.

## Endpoints

Generated from the OpenAPI document with
`python3 -I tests/docs/api-table.py`. `python3 -I tests/docs/api-table.py --check`
compares the OpenAPI document, the route table (`ROUTES`) and the router
calls in `crates/rr-web/src` and exits with 1 on any difference.

<!-- BEGIN api-table.py -->
| Method | Path | Minimum role | Description |
|---|---|---|---|
| POST | `/api/v1/apply` | admin | Create or update remotes and repositories (as `rustyrepo apply`) |
| GET | `/api/v1/audit` | admin | Audit log, newest first |
| POST | `/api/v1/auth/login` | public | Log in with a password (root or LDAP). Sets the session cookie, or with `token` returns a personal token (CLI login). |
| POST | `/api/v1/auth/logout` | authenticated | End the session; `logout_url` ends the identity provider session too |
| GET | `/api/v1/auth/me` | authenticated | The caller: principal, kind, role, CSRF token, session end |
| GET | `/api/v1/auth/oidc/callback` | public | OIDC redirect URI |
| POST | `/api/v1/auth/oidc/device` | public | Start an OIDC device login (CLI) |
| POST | `/api/v1/auth/oidc/device/poll` | public | Poll a device login; 202 while pending, then a personal token |
| GET | `/api/v1/auth/oidc/login` | public | Start an OIDC login (redirect to the identity provider) |
| GET | `/api/v1/auth/providers` | public | Available login methods |
| GET | `/api/v1/auth/tokens` | personal | Own personal tokens |
| POST | `/api/v1/auth/tokens` | personal | Create a personal token (expires; role at most the caller's) |
| DELETE | `/api/v1/auth/tokens/{id}` | personal | Delete an own personal token |
| GET | `/api/v1/content-users` | admin | Users of the content listener |
| PUT | `/api/v1/content-users/{name}` | admin | Create a content user or set the password |
| DELETE | `/api/v1/content-users/{name}` | admin | Delete a content user |
| GET | `/api/v1/export` | admin | Export remotes and repositories as a document for `apply` |
| GET | `/api/v1/jobs` | viewer | List jobs, newest first |
| GET | `/api/v1/jobs/{id}` | viewer | Show a job |
| POST | `/api/v1/jobs/{id}/cancel` | operator | Cancel a queued or running job |
| GET | `/api/v1/jobs/{id}/events` | viewer | Live job log as server-sent events: `log` per line, `end` with the job |
| GET | `/api/v1/jobs/{id}/log` | viewer | Job log (whole lines from a byte offset; X-Log-Offset gives the next offset) |
| GET | `/api/v1/keys` | viewer | List signing keys (public parts) |
| POST | `/api/v1/keys` | admin | Generate a signing key |
| POST | `/api/v1/keys/import` | admin | Import an existing OpenPGP secret key |
| GET | `/api/v1/keys/{name}` | viewer | Armored public key |
| DELETE | `/api/v1/keys/{name}` | admin | Delete a signing key |
| POST | `/api/v1/maintenance/gc` | operator | Queue garbage collection and job log retention (or a dry run that only reports) |
| GET | `/api/v1/maintenance/usage` | operator | Disk usage per repository and of the package pool (lists the whole pool) |
| POST | `/api/v1/maintenance/verify` | operator | Queue a pool verification: re-hash every blob and check that every referenced blob exists |
| GET | `/api/v1/openapi.json` | public | This document |
| GET | `/api/v1/publications` | viewer | List publications |
| PUT | `/api/v1/publications/{path}` | operator | Point a publication at a snapshot (promotion) |
| DELETE | `/api/v1/publications/{path}` | admin | Unpublish |
| GET | `/api/v1/remotes` | viewer | List remotes (secrets redacted) |
| GET | `/api/v1/remotes/{name}` | viewer | Show a remote |
| DELETE | `/api/v1/remotes/{name}` | admin | Delete a remote |
| POST | `/api/v1/remotes/{name}/recheck` | operator | Request skipped packages again at the next sync |
| GET | `/api/v1/remotes/{name}/skips` | viewer | Packages skipped as inaccessible |
| POST | `/api/v1/remotes/{name}/test` | operator | Connection test: fetch and verify the upstream top-level metadata with the remote's credentials |
| GET | `/api/v1/repositories` | viewer | List repositories with latest snapshot and last job |
| GET | `/api/v1/repositories/{name}` | viewer | Show a repository |
| DELETE | `/api/v1/repositories/{name}` | admin | Unpublish and delete a repository |
| GET | `/api/v1/repositories/{name}/closure` | viewer | Dependency closure: requirements nothing in the repository or its lookaside repositories satisfies (like dnf repoclosure) |
| GET | `/api/v1/repositories/{name}/snapshots` | viewer | List snapshots |
| POST | `/api/v1/repositories/{name}/sync` | operator | Queue a sync |
| GET | `/api/v1/repositories/{name}/uploads` | viewer | List uploaded packages |
| POST | `/api/v1/repositories/{name}/uploads` | operator | Upload packages (multipart, one part per file) and queue an upload job |
| POST | `/api/v1/repositories/{name}/uploads/remove` | operator | Remove uploaded packages matching paths, NEVRAs or name globs |
| GET | `/api/v1/sessions` | admin | Active login sessions |
| DELETE | `/api/v1/sessions` | admin | End all sessions of a principal and revoke their personal tokens |
| GET | `/api/v1/snapshots/{id}` | viewer | Show a snapshot |
| DELETE | `/api/v1/snapshots/{id}` | admin | Delete an unpublished snapshot |
| GET | `/api/v1/snapshots/{id}/diff` | viewer | Packages added, removed, updated and skipped compared with another snapshot of the repository |
| GET | `/api/v1/status` | viewer | Daemon status |
| GET | `/api/v1/tokens` | admin | All API tokens |
| POST | `/api/v1/tokens` | admin | Create a service-account token |
| DELETE | `/api/v1/tokens/{id}` | admin | Delete any token |
<!-- END api-table.py -->

Outside `/api/v1` on the same listener (no authentication):

| Method | Path | Description |
|---|---|---|
| GET | `/healthz` | Liveness: always `ok` |
| GET | `/readyz` | Readiness: `200 ready` when the database answers, else `503` (`rustyrepo health` calls it) |
| GET | `/metrics` | Prometheus metrics |
| GET | `/ui/` | Web UI (`/` redirects here) |

## Examples

The examples use these variables:

```sh
RR=https://rr-admin.example.com      # admin listener
export RR_TOKEN=rr_0123456789abcdef…  # placeholder
auth=(-H "Authorization: Bearer $RR_TOKEN")
```

### Create a token

On the server, with access to the database:

```sh
rustyrepo token create ci-sync --role operator --repo vendor-x-el9 --expires 90d
```

Through the API, with an admin token:

```sh
curl -fsS "${auth[@]}" -H 'Content-Type: application/json' \
    -d '{"name": "ci-sync", "role": "operator", "repositories": ["vendor-x-el9"], "expires_in": "90d"}' \
    "$RR/api/v1/tokens"
```

```json
{"expires_at": 1805604195, "id": 3, "name": "ci-sync", "repositories": ["vendor-x-el9"],
 "role": "operator", "token": "rr_…"}
```

Store `token` now; it cannot be shown again. Omit `repositories` for an
unscoped token, omit `expires_in` for a token without expiry. Delete it with
`DELETE /api/v1/tokens/{id}`.

### Trigger a sync and wait for the job

```sh
job=$(curl -fsS "${auth[@]}" -X POST "$RR/api/v1/repositories/vendor-x-el9/sync" | jq -r .job)

while :; do
    state=$(curl -fsS "${auth[@]}" "$RR/api/v1/jobs/$job" | jq -r .state)
    case $state in queued|running) sleep 5 ;; *) break ;; esac
done
echo "job $job: $state"
curl -fsS "${auth[@]}" "$RR/api/v1/jobs/$job" | jq '.error, .stats.snapshot_id, .stats.skipped'
[ "$state" = succeeded ] || [ "$state" = warning ]
```

To build a new snapshot even if upstream has not changed, send
`-H 'Content-Type: application/json' -d '{"force": true}'`. To stream the
log instead of polling:

```sh
curl -sSN "${auth[@]}" "$RR/api/v1/jobs/$job/events"
```

### Publish a snapshot

Needs an operator token without repository scope. Find the snapshot
(newest first), look at what changed, then point the pinned publication
at it:

```sh
curl -fsS "${auth[@]}" "$RR/api/v1/repositories/vendor-x-el9/snapshots" | jq '.[0].id'
curl -fsS "${auth[@]}" "$RR/api/v1/snapshots/42/diff"

curl -fsS "${auth[@]}" -X PUT -H 'Content-Type: application/json' \
    -d '{"source": "42"}' "$RR/api/v1/publications/vendor-x/el9/prod"
# {"path":"vendor-x/el9/prod","snapshot":42}
```

`source` is a snapshot ID (`42` or `#42`) or another publication path
(`"vendor-x/el9/latest"`) whose current snapshot is promoted. The
publication must be declared in the repository's configuration, and the
snapshot must belong to that repository. `DELETE /api/v1/publications/{path}`
unpublishes (admin).

### Apply declarations and export them

`POST /api/v1/apply` creates or updates remotes and repositories, like
`rustyrepo apply -f` (admin). The body has the keys `remotes` and
`repositories` of the configuration files (see
[admin-guide.md](admin-guide.md#6-remotes-repositories-and-signing-keys)):
YAML with `Content-Type: application/yaml`; JSON with
`Content-Type: application/json` (in both, `remotes` and `repositories` are
mappings by name or lists of objects that carry their `name`); or TOML
(`[[remote]]`, `[[repository]]`) with any other content type. `?dry_run=true` only
reports.

```sh
curl -fsS "${auth[@]}" -H 'Content-Type: application/yaml' \
    --data-binary @60-vendor-x.yaml "$RR/api/v1/apply?dry_run=true"

curl -fsS "${auth[@]}" "$RR/api/v1/export"                 # YAML
curl -fsS "${auth[@]}" "$RR/api/v1/export?format=toml"     # TOML
```

The response lists a change per object (`action` is `create`, `update` or
`unchanged`, with `kind` and `name`). `signing_keys` are refused with `400`:
their files are paths on the server, so they belong in the server's
configuration. When the daemon runs with a configuration directory, the
definitions changed through this endpoint are also written to
`zz-rustyrepo-managed.yaml` in that directory, so that a reload keeps them
(see the administration guide,
[Changes made in the web UI or through the API](admin-guide.md#changes-made-in-the-web-ui-or-through-the-api)).
If that file cannot be written, the response carries a `config_warning`.
Deleting a remote or repository that another configuration file declares
is refused with `409`.

### Import a signing key

Needs an admin token. The body carries an ASCII-armored OpenPGP secret key
and, if the key is protected, its passphrase. The passphrase is used once
to unlock the key and is not stored.

```sh
jq -n --arg name repo-2027 --rawfile key repo-2027.secret.asc --arg pass "$PASSPHRASE" \
    '{name: $name, secret_key: $key, passphrase: $pass}' |
curl -fsS "${auth[@]}" -H 'Content-Type: application/json' -d @- "$RR/api/v1/keys/import"
```

The answer is `201 Created` with the key (name and fingerprint, as in
`GET /api/v1/keys`, including the armored public key). A name that is
already in use, a wrong passphrase or a
key that cannot sign gives `400`. The import is recorded in the audit log
as `key.import`.

### Upload packages

The repository needs strategy `hosted`, or strategy `rebuild` with
`sources: [upload]` (see
[vendor-repositories.md](vendor-repositories.md#strategy-rebuild)). Every
multipart part with a file name ending in `.rpm` or `.deb` is a package; the
field name does not matter. There is no request size limit.

```sh
curl -fsS "${auth[@]}" \
    -F "file=@vendor-x-hotfix-1.2.3-1.el9.x86_64.rpm" \
    -F "file=@vendor-x-tools-1.2.3-1.el9.noarch.rpm" \
    "$RR/api/v1/repositories/local-el9/uploads"
# {"job":17}
```

Add `?replace=true` to overwrite a package that has the same file name but
different content. The upload job regenerates and republishes the
repository; poll it like a sync job. To remove uploaded packages:

```sh
curl -fsS "${auth[@]}" -H 'Content-Type: application/json' \
    -d '{"patterns": ["vendor-x-hotfix*"]}' \
    "$RR/api/v1/repositories/local-el9/uploads/remove"
```
