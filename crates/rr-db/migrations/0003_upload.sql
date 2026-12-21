-- Packages uploaded into repositories with `sources = ["upload"]`.
CREATE TABLE upload (
    id            INTEGER PRIMARY KEY,
    repository_id INTEGER NOT NULL REFERENCES repository(id) ON DELETE CASCADE,
    path          TEXT NOT NULL,           -- path inside the repository
    sha256        TEXT NOT NULL,
    size          INTEGER NOT NULL,
    nevra         TEXT NOT NULL,
    uploaded_at   INTEGER NOT NULL,
    uploaded_by   TEXT NOT NULL,
    UNIQUE (repository_id, path)
);

-- Parsed package headers, keyed by blob (incremental metadata generation).
CREATE TABLE package_meta (
    sha256     TEXT PRIMARY KEY,
    format     TEXT NOT NULL,
    meta       BLOB NOT NULL,              -- zstd-compressed JSON
    created_at INTEGER NOT NULL
);
