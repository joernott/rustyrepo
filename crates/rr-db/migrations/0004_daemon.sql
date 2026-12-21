-- Service-account API tokens (phase 4). Only a SHA-256 of the token is stored.
CREATE TABLE api_token (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    token_hash  TEXT NOT NULL UNIQUE,
    created_at  INTEGER NOT NULL,
    created_by  TEXT NOT NULL,
    last_used   INTEGER
);

-- Last time the scheduler fired for a repository (missed-run detection).
CREATE TABLE schedule_state (
    repository_id INTEGER PRIMARY KEY REFERENCES repository(id) ON DELETE CASCADE,
    last_fired    INTEGER NOT NULL
);

-- Users for basic authentication on the content listener.
CREATE TABLE content_user (
    name          TEXT PRIMARY KEY,
    password_hash TEXT NOT NULL,           -- argon2 PHC string
    created_at    INTEGER NOT NULL
);
