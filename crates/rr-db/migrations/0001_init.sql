-- Rustyrepo initial schema. Timestamps are Unix seconds (UTC).
-- Specs of remotes and repositories are stored as JSON documents, so the
-- configuration model can evolve without a migration for every new option.

CREATE TABLE remote (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    format      TEXT NOT NULL CHECK (format IN ('rpm', 'deb')),
    spec        TEXT NOT NULL,              -- JSON, secrets sealed with the master key
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE TABLE repository (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    format      TEXT NOT NULL CHECK (format IN ('rpm', 'deb')),
    strategy    TEXT NOT NULL CHECK (strategy IN ('mirror', 'prune', 'rebuild')),
    spec        TEXT NOT NULL,              -- JSON
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE TABLE snapshot (
    id             INTEGER PRIMARY KEY,
    repository_id  INTEGER NOT NULL REFERENCES repository(id) ON DELETE CASCADE,
    created_at     INTEGER NOT NULL,
    job_id         INTEGER REFERENCES job(id) ON DELETE SET NULL,
    -- Identifies the upstream state the snapshot was built from (e.g. the
    -- checksum of repomd.xml), used to detect "no change".
    upstream_token TEXT,
    file_count     INTEGER NOT NULL DEFAULT 0,
    total_size     INTEGER NOT NULL DEFAULT 0,
    summary        TEXT NOT NULL DEFAULT '{}' -- JSON: stats, skipped packages, warnings
);
CREATE INDEX snapshot_repo ON snapshot(repository_id, id);

CREATE TABLE snapshot_entry (
    snapshot_id  INTEGER NOT NULL REFERENCES snapshot(id) ON DELETE CASCADE,
    path         TEXT NOT NULL,
    sha256       TEXT NOT NULL,
    size         INTEGER NOT NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('package', 'metadata', 'other')),
    PRIMARY KEY (snapshot_id, path)
) WITHOUT ROWID;
CREATE INDEX snapshot_entry_sha ON snapshot_entry(sha256);

-- Packages a remote lists but that we may not download (concept §4.5).
CREATE TABLE skip_entry (
    remote_id     INTEGER NOT NULL REFERENCES remote(id) ON DELETE CASCADE,
    path          TEXT NOT NULL,
    reason        TEXT NOT NULL,
    status        INTEGER,                  -- HTTP status, if any
    first_seen    INTEGER NOT NULL,
    last_checked  INTEGER NOT NULL,
    PRIMARY KEY (remote_id, path)
) WITHOUT ROWID;

CREATE TABLE publication (
    id             INTEGER PRIMARY KEY,
    repository_id  INTEGER NOT NULL REFERENCES repository(id) ON DELETE CASCADE,
    path           TEXT NOT NULL UNIQUE,    -- URL path below public/
    follow_latest  INTEGER NOT NULL DEFAULT 0,
    snapshot_id    INTEGER REFERENCES snapshot(id) ON DELETE RESTRICT,
    tree           TEXT,                    -- tree directory name below trees/
    published_at   INTEGER
);

CREATE TABLE signing_key (
    id               INTEGER PRIMARY KEY,
    name             TEXT NOT NULL UNIQUE,
    fingerprint      TEXT NOT NULL,
    public_key       TEXT NOT NULL,         -- ASCII armored
    secret_key       TEXT,                  -- sealed; NULL when an external signer is used
    external_command TEXT,
    created_at       INTEGER NOT NULL
);

CREATE TABLE job (
    id             INTEGER PRIMARY KEY,
    kind           TEXT NOT NULL,           -- sync, publish, gc, verify, …
    repository_id  INTEGER REFERENCES repository(id) ON DELETE SET NULL,
    state          TEXT NOT NULL CHECK (state IN ('queued', 'running', 'succeeded', 'warning', 'failed', 'cancelled')),
    requested_by   TEXT NOT NULL,
    params         TEXT NOT NULL DEFAULT '{}',
    stats          TEXT NOT NULL DEFAULT '{}',
    error          TEXT,
    created_at     INTEGER NOT NULL,
    started_at     INTEGER,
    finished_at    INTEGER
);
CREATE INDEX job_state ON job(state, id);
CREATE INDEX job_repo ON job(repository_id, id);

CREATE TABLE audit_log (
    id         INTEGER PRIMARY KEY,
    at         INTEGER NOT NULL,
    actor      TEXT NOT NULL,
    action     TEXT NOT NULL,
    target     TEXT,
    source     TEXT,                        -- IP address or "cli"
    details    TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX audit_at ON audit_log(at);
