-- Release monitors (rr-core::monitor) and what they found.
CREATE TABLE monitor (
    id              INTEGER PRIMARY KEY,
    name            TEXT NOT NULL UNIQUE,
    spec            TEXT NOT NULL,          -- JSON, secrets sealed with the master key
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL,
    -- Last check: the newest version upstream (and its tag, release assets).
    checked_at      INTEGER,
    latest_version  TEXT,
    latest_tag      TEXT,
    assets          TEXT,                   -- JSON [{name, url}]
    error           TEXT,                   -- of the last check or action
    failing_since   INTEGER,
    -- The version whose action ran or that was acknowledged.
    handled_version TEXT,
    handled_at      INTEGER,
    handled_by      TEXT
);

-- Entries of "needs attention" that someone acknowledged, by key.
CREATE TABLE attention_ack (
    key      TEXT PRIMARY KEY,
    acked_at INTEGER NOT NULL,
    acked_by TEXT NOT NULL
);
