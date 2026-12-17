-- Notes published as public pages. The pages themselves are files in the
-- shares folder, this is the list the sync side works from.
CREATE TABLE shares (
    id         TEXT PRIMARY KEY,
    vault_id   TEXT NOT NULL REFERENCES vaults (id) ON DELETE CASCADE,
    file_id    TEXT NOT NULL,
    -- What links to this note from other shared pages point at.
    link       TEXT NOT NULL UNIQUE,
    -- Version of the note the page was made from. 0 until a page is published.
    version    INTEGER NOT NULL DEFAULT 0,
    -- Set by the publishing device, to tell whether a page would change.
    digest     TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (vault_id, file_id)
);
