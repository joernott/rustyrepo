-- Authentication (phase 5).

-- API tokens: service accounts (role, optional repository scope, optional
-- expiry) and personal tokens of LDAP/OIDC users (always expire). Names are
-- unique per owner (service tokens have owner ''). Tokens from phase 4 were
-- unrestricted: they become admin service tokens.
CREATE TABLE api_token_new (
    id           INTEGER PRIMARY KEY,
    name         TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    kind         TEXT NOT NULL DEFAULT 'service',   -- service | personal
    owner        TEXT NOT NULL DEFAULT '',          -- personal: "ldap:alice" / "oidc:alice"
    role         TEXT NOT NULL DEFAULT 'admin',     -- viewer | operator | admin
    repositories TEXT,                              -- JSON array, NULL = all
    created_at   INTEGER NOT NULL,
    created_by   TEXT NOT NULL,
    last_used    INTEGER,
    expires_at   INTEGER,
    UNIQUE (owner, name)
);
INSERT INTO api_token_new (id, name, token_hash, created_at, created_by, last_used)
    SELECT id, name, token_hash, created_at, created_by, last_used FROM api_token;
DROP TABLE api_token;
ALTER TABLE api_token_new RENAME TO api_token;

-- Server-side sessions of the admin listener. Only a SHA-256 of the cookie
-- value is stored.
CREATE TABLE session (
    id_hash      TEXT PRIMARY KEY,
    principal    TEXT NOT NULL,            -- "root", "ldap:alice", "oidc:alice"
    role         TEXT NOT NULL,
    csrf         TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,         -- absolute end
    last_seen    INTEGER NOT NULL,         -- for the idle timeout
    ip           TEXT,
    user_agent   TEXT,
    id_token     TEXT                      -- OIDC: id_token_hint for logout
);
CREATE INDEX session_principal ON session(principal);

-- Local accounts: only the break-glass account "root".
CREATE TABLE local_account (
    name          TEXT PRIMARY KEY,
    password_hash TEXT NOT NULL,           -- argon2id PHC string
    updated_at    INTEGER NOT NULL
);
