CREATE TABLE users (
    id          INTEGER PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    key_hash    TEXT NOT NULL,
    quota_bytes INTEGER,
    created_at  INTEGER NOT NULL
);

CREATE TABLE devices (
    id           INTEGER PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER,
    revoked_at   INTEGER
);

CREATE INDEX devices_user ON devices (user_id);

CREATE TABLE vaults (
    id           TEXT PRIMARY KEY,
    user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    label        TEXT NOT NULL,
    envelope     TEXT NOT NULL,
    seq          INTEGER NOT NULL DEFAULT 0,
    history_days INTEGER NOT NULL,
    created_at   INTEGER NOT NULL
);

CREATE INDEX vaults_user ON vaults (user_id);

-- The current version of every file, deleted ones included (as tombstones).
CREATE TABLE files (
    vault_id   TEXT NOT NULL REFERENCES vaults (id) ON DELETE CASCADE,
    id         TEXT NOT NULL,
    version    INTEGER NOT NULL,
    seq        INTEGER NOT NULL,
    deleted    INTEGER NOT NULL,
    path_tag   TEXT NOT NULL,
    meta       TEXT NOT NULL,
    blob       TEXT,
    size       INTEGER NOT NULL,
    device_id  INTEGER,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (vault_id, id)
) WITHOUT ROWID;

CREATE UNIQUE INDEX files_seq ON files (vault_id, seq);
-- Two live files of a vault cannot have the same path.
CREATE UNIQUE INDEX files_path ON files (vault_id, path_tag) WHERE deleted = 0;

-- Every version that is still kept, the current one included.
CREATE TABLE versions (
    vault_id   TEXT NOT NULL REFERENCES vaults (id) ON DELETE CASCADE,
    file_id    TEXT NOT NULL,
    version    INTEGER NOT NULL,
    seq        INTEGER NOT NULL,
    deleted    INTEGER NOT NULL,
    path_tag   TEXT NOT NULL,
    meta       TEXT NOT NULL,
    blob       TEXT,
    size       INTEGER NOT NULL,
    device_id  INTEGER,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (vault_id, file_id, version)
) WITHOUT ROWID;

CREATE INDEX versions_blob ON versions (vault_id, blob);

-- Encrypted file contents on disk. A blob may be uploaded before the version
-- that refers to it is pushed.
CREATE TABLE blobs (
    vault_id   TEXT NOT NULL REFERENCES vaults (id) ON DELETE CASCADE,
    hash       TEXT NOT NULL,
    size       INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (vault_id, hash)
) WITHOUT ROWID;

-- How far each device has pulled each vault. Tells the server which old
-- versions a device may still need as the base of a merge.
CREATE TABLE device_vaults (
    device_id  INTEGER NOT NULL REFERENCES devices (id) ON DELETE CASCADE,
    vault_id   TEXT NOT NULL REFERENCES vaults (id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (device_id, vault_id)
) WITHOUT ROWID;
