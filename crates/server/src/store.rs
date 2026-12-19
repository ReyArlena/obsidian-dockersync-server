//! Everything that reads or writes the database.

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::error::{ApiError, ApiResult};
use crate::util::{is_base64, is_hex, now_ms};

const MAX_META_LEN: usize = 16 * 1024;

// Users

#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub quota_bytes: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct UserSummary {
    pub user: User,
    pub devices: i64,
    pub vaults: i64,
    pub used_bytes: i64,
}

/// User names are short, lowercase and safe to type on a phone.
pub fn valid_user_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.')
}

fn user_from(row: &Row) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        quota_bytes: row.get(2)?,
        created_at: row.get(3)?,
    })
}

pub fn create_user(conn: &Connection, name: &str, key_hash: &str, quota_bytes: Option<i64>) -> ApiResult<User> {
    if !valid_user_name(name) {
        return Err(ApiError::bad(
            "user names are 1 to 32 characters: a-z, 0-9, dash, underscore, dot",
        ));
    }
    if find_user(conn, name)?.is_some() {
        return Err(ApiError::Conflict(format!("user {name} already exists")));
    }
    conn.execute(
        "INSERT INTO users (name, key_hash, quota_bytes, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![name, key_hash, quota_bytes, now_ms()],
    )?;
    Ok(find_user(conn, name)?.expect("the user was just inserted"))
}

pub fn find_user(conn: &Connection, name: &str) -> ApiResult<Option<User>> {
    Ok(conn
        .query_row(
            "SELECT id, name, quota_bytes, created_at FROM users WHERE name = ?1",
            [name],
            user_from,
        )
        .optional()?)
}

/// The user if the name and the hash of the account key match.
pub fn check_account_key(conn: &Connection, name: &str, key_hash: &str) -> ApiResult<Option<User>> {
    Ok(conn
        .query_row(
            "SELECT id, name, quota_bytes, created_at FROM users WHERE name = ?1 AND key_hash = ?2",
            [name, key_hash],
            user_from,
        )
        .optional()?)
}

pub fn set_account_key(conn: &Connection, user_id: i64, key_hash: &str) -> ApiResult<()> {
    conn.execute(
        "UPDATE users SET key_hash = ?2 WHERE id = ?1",
        params![user_id, key_hash],
    )?;
    Ok(())
}

pub fn set_quota(conn: &Connection, user_id: i64, quota_bytes: Option<i64>) -> ApiResult<()> {
    conn.execute(
        "UPDATE users SET quota_bytes = ?2 WHERE id = ?1",
        params![user_id, quota_bytes],
    )?;
    Ok(())
}

pub fn list_users(conn: &Connection) -> ApiResult<Vec<UserSummary>> {
    let mut statement = conn.prepare(
        "SELECT u.id, u.name, u.quota_bytes, u.created_at,
                (SELECT COUNT(*) FROM devices d WHERE d.user_id = u.id AND d.revoked_at IS NULL),
                (SELECT COUNT(*) FROM vaults v WHERE v.user_id = u.id),
                (SELECT COALESCE(SUM(b.size), 0) FROM blobs b JOIN vaults v ON v.id = b.vault_id WHERE v.user_id = u.id)
         FROM users u ORDER BY u.name",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(UserSummary {
            user: user_from(row)?,
            devices: row.get(4)?,
            vaults: row.get(5)?,
            used_bytes: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What deleting a user or a vault leaves on disk for the caller to remove.
#[derive(Debug, Default)]
pub struct Leftovers {
    /// Vaults whose blob folders are to be deleted.
    pub vaults: Vec<String>,
    /// Shares whose pages are to be taken down.
    pub shares: Vec<Share>,
}

/// Removes a user and everything they own.
pub fn delete_user(conn: &mut Connection, user_id: i64) -> ApiResult<Leftovers> {
    let tx = conn.transaction()?;
    let vaults: Vec<String> = {
        let mut statement = tx.prepare("SELECT id FROM vaults WHERE user_id = ?1")?;
        statement
            .query_map([user_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut shares = Vec::new();
    for vault in &vaults {
        shares.extend(list_shares(&tx, vault)?);
    }
    tx.execute("DELETE FROM users WHERE id = ?1", [user_id])?;
    tx.commit()?;
    Ok(Leftovers { vaults, shares })
}

pub fn used_bytes(conn: &Connection, user_id: i64) -> ApiResult<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(SUM(b.size), 0) FROM blobs b JOIN vaults v ON v.id = b.vault_id WHERE v.user_id = ?1",
        [user_id],
        |row| row.get(0),
    )?)
}

// Devices

#[derive(Debug, Clone, Serialize)]
pub struct Device {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked: bool,
}

/// Who a request comes from.
#[derive(Debug, Clone)]
pub struct Session {
    pub user: User,
    pub device_id: i64,
}

pub fn create_device(conn: &Connection, user_id: i64, name: &str, token_hash: &str) -> ApiResult<i64> {
    let now = now_ms();
    conn.execute(
        "INSERT INTO devices (user_id, name, token_hash, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![user_id, name, token_hash, now],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Whether a device of the user that is signed in has this name. Upper and
/// lower case count as the same, as they do in the name of a file on most
/// devices, and a conflict copy carries the name of its device.
pub fn device_name_taken(conn: &Connection, user_id: i64, name: &str) -> ApiResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM devices
         WHERE user_id = ?1 AND revoked_at IS NULL AND lower(name) = lower(?2))",
        params![user_id, name],
        |row| row.get(0),
    )?)
}

/// The session of a device token, if it is known and not revoked. Also notes
/// that the device was seen, at most once a minute.
pub fn session_for_token(conn: &Connection, token_hash: &str) -> ApiResult<Option<Session>> {
    let found = conn
        .query_row(
            "SELECT u.id, u.name, u.quota_bytes, u.created_at, d.id, d.last_seen_at
             FROM devices d JOIN users u ON u.id = d.user_id
             WHERE d.token_hash = ?1 AND d.revoked_at IS NULL",
            [token_hash],
            |row| Ok((user_from(row)?, row.get::<_, i64>(4)?, row.get::<_, Option<i64>>(5)?)),
        )
        .optional()?;
    let Some((user, device_id, last_seen)) = found else {
        return Ok(None);
    };
    let now = now_ms();
    if last_seen.is_none_or(|seen| now - seen > 60_000) {
        conn.execute(
            "UPDATE devices SET last_seen_at = ?2 WHERE id = ?1",
            params![device_id, now],
        )?;
    }
    Ok(Some(Session { user, device_id }))
}

pub fn list_devices(conn: &Connection, user_id: i64, include_revoked: bool) -> ApiResult<Vec<Device>> {
    let mut statement = conn.prepare(
        "SELECT id, name, created_at, last_seen_at, revoked_at IS NOT NULL FROM devices
         WHERE user_id = ?1 AND (?2 OR revoked_at IS NULL) ORDER BY created_at",
    )?;
    let rows = statement.query_map(params![user_id, include_revoked], |row| {
        Ok(Device {
            id: row.get(0)?,
            name: row.get(1)?,
            created_at: row.get(2)?,
            last_seen_at: row.get(3)?,
            revoked: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Revokes one device of a user, or all of them. Returns how many.
pub fn revoke_devices(conn: &Connection, user_id: i64, device_id: Option<i64>) -> ApiResult<usize> {
    let changed = conn.execute(
        "UPDATE devices SET revoked_at = ?3 WHERE user_id = ?1 AND revoked_at IS NULL AND (?2 IS NULL OR id = ?2)",
        params![user_id, device_id, now_ms()],
    )?;
    Ok(changed)
}

// Vaults

#[derive(Debug, Clone, Serialize)]
pub struct Vault {
    pub id: String,
    pub label: String,
    pub seq: i64,
    pub history_days: i64,
    pub created_at: i64,
}

fn vault_from(row: &Row) -> rusqlite::Result<Vault> {
    Ok(Vault {
        id: row.get(0)?,
        label: row.get(1)?,
        seq: row.get(2)?,
        history_days: row.get(3)?,
        created_at: row.get(4)?,
    })
}

const VAULT_COLUMNS: &str = "id, label, seq, history_days, created_at";

pub fn create_vault(
    conn: &Connection,
    user_id: i64,
    id: &str,
    label: &str,
    envelope: &str,
    history_days: i64,
) -> ApiResult<Vault> {
    let exists: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM vaults WHERE id = ?1)", [id], |row| {
        row.get(0)
    })?;
    if exists {
        return Err(ApiError::Conflict("a vault with this id already exists".into()));
    }
    conn.execute(
        "INSERT INTO vaults (id, user_id, label, envelope, history_days, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, user_id, label, envelope, history_days, now_ms()],
    )?;
    find_vault(conn, user_id, id)
}

pub fn list_vaults(conn: &Connection, user_id: i64) -> ApiResult<Vec<Vault>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {VAULT_COLUMNS} FROM vaults WHERE user_id = ?1 ORDER BY created_at"
    ))?;
    let rows = statement.query_map([user_id], vault_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The vault, if it belongs to the user. A vault of someone else is reported
/// as not found, so ids cannot be probed.
pub fn find_vault(conn: &Connection, user_id: i64, id: &str) -> ApiResult<Vault> {
    conn.query_row(
        &format!("SELECT {VAULT_COLUMNS} FROM vaults WHERE id = ?1 AND user_id = ?2"),
        params![id, user_id],
        vault_from,
    )
    .optional()?
    .ok_or(ApiError::NotFound("vault"))
}

pub fn vault_envelope(conn: &Connection, user_id: i64, id: &str) -> ApiResult<String> {
    conn.query_row(
        "SELECT envelope FROM vaults WHERE id = ?1 AND user_id = ?2",
        params![id, user_id],
        |row| row.get(0),
    )
    .optional()?
    .ok_or(ApiError::NotFound("vault"))
}

pub fn update_vault(
    conn: &Connection,
    user_id: i64,
    id: &str,
    label: Option<&str>,
    history_days: Option<i64>,
    envelope: Option<&str>,
) -> ApiResult<Vault> {
    find_vault(conn, user_id, id)?;
    conn.execute(
        "UPDATE vaults SET label = COALESCE(?2, label), history_days = COALESCE(?3, history_days),
                           envelope = COALESCE(?4, envelope) WHERE id = ?1",
        params![id, label, history_days, envelope],
    )?;
    find_vault(conn, user_id, id)
}

/// Deletes a vault. Returns its shares, whose pages the caller has to take down.
pub fn delete_vault(conn: &Connection, user_id: i64, id: &str) -> ApiResult<Vec<Share>> {
    find_vault(conn, user_id, id)?;
    let shares = list_shares(conn, id)?;
    conn.execute("DELETE FROM vaults WHERE id = ?1", [id])?;
    Ok(shares)
}

// Files

/// One version of a file as clients see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileRecord {
    pub id: String,
    pub version: i64,
    pub seq: i64,
    pub deleted: bool,
    pub path_tag: String,
    pub meta: String,
    pub blob: Option<String>,
    pub size: i64,
    pub device: Option<i64>,
    pub time: i64,
}

fn record_from(row: &Row) -> rusqlite::Result<FileRecord> {
    Ok(FileRecord {
        id: row.get(0)?,
        version: row.get(1)?,
        seq: row.get(2)?,
        deleted: row.get(3)?,
        path_tag: row.get(4)?,
        meta: row.get(5)?,
        blob: row.get(6)?,
        size: row.get(7)?,
        device: row.get(8)?,
        time: row.get(9)?,
    })
}

const FILE_COLUMNS: &str = "id, version, seq, deleted, path_tag, meta, blob, size, device_id, updated_at";
const VERSION_COLUMNS: &str = "file_id, version, seq, deleted, path_tag, meta, blob, size, device_id, created_at";

#[derive(Debug, Serialize)]
pub struct Changes {
    pub changes: Vec<FileRecord>,
    /// Pass this as `since` to get the next page.
    pub next: i64,
    /// The newest sequence number of the vault.
    pub head: i64,
    pub more: bool,
}

/// Files changed after `since`, oldest first. Also records that the device
/// has everything up to `since`.
pub fn changes_since(conn: &Connection, vault: &Vault, device_id: i64, since: i64, limit: i64) -> ApiResult<Changes> {
    let mut statement = conn.prepare(&format!(
        "SELECT {FILE_COLUMNS} FROM files WHERE vault_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3"
    ))?;
    let mut changes: Vec<FileRecord> = statement
        .query_map(params![vault.id, since, limit + 1], record_from)?
        .collect::<rusqlite::Result<_>>()?;
    let more = changes.len() as i64 > limit;
    changes.truncate(limit as usize);
    let next = changes.last().map_or(since.min(vault.seq), |record| record.seq);

    conn.execute(
        "INSERT INTO device_vaults (device_id, vault_id, seq, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (device_id, vault_id) DO UPDATE SET seq = excluded.seq, updated_at = excluded.updated_at",
        params![device_id, vault.id, since.min(vault.seq), now_ms()],
    )?;
    Ok(Changes {
        changes,
        next,
        head: vault.seq,
        more,
    })
}

/// A change a client wants to make to one file.
#[derive(Debug, Clone, Deserialize)]
pub struct Change {
    pub id: String,
    /// The version the client last saw, 0 for a file that is new.
    pub base_version: i64,
    #[serde(default)]
    pub deleted: bool,
    pub path_tag: String,
    pub meta: String,
    #[serde(default)]
    pub blob: Option<String>,
    #[serde(default)]
    pub size: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    /// Accepted.
    Ok { id: String, version: i64, seq: i64 },
    /// The file changed since `base_version`. `current` is what the server has, or null if it has no such file.
    Conflict { id: String, current: Option<FileRecord> },
    /// Another live file already has this path.
    PathTaken { id: String, other: FileRecord },
    /// The change itself is not valid.
    Invalid { id: String, message: String },
}

fn find_file(conn: &Connection, vault_id: &str, file_id: &str) -> rusqlite::Result<Option<FileRecord>> {
    conn.query_row(
        &format!("SELECT {FILE_COLUMNS} FROM files WHERE vault_id = ?1 AND id = ?2"),
        [vault_id, file_id],
        record_from,
    )
    .optional()
}

fn validate(change: &Change) -> Result<(), String> {
    if !is_hex(&change.id, 32) {
        return Err("id must be 32 lowercase hex characters".into());
    }
    if change.base_version < 0 {
        return Err("base_version must not be negative".into());
    }
    if !is_hex(&change.path_tag, 64) {
        return Err("path_tag must be 64 lowercase hex characters".into());
    }
    if !is_base64(&change.meta) || change.meta.len() > MAX_META_LEN {
        return Err("meta must be base64 of at most 16 KiB".into());
    }
    if change.size < 0 {
        return Err("size must not be negative".into());
    }
    match (&change.blob, change.deleted) {
        (Some(_), true) => Err("a deleted file has no blob".into()),
        (None, false) => Err("blob is required".into()),
        (Some(blob), false) if !is_hex(blob, 64) => Err("blob must be 64 lowercase hex characters".into()),
        _ => Ok(()),
    }
}

/// Applies a list of changes inside the caller's transaction. Each one is
/// accepted or rejected on its own, in order, with one exception: files that
/// take each other's paths (two notes that swap names) are accepted together,
/// since no order would let them through one by one.
pub fn apply_batch(
    tx: &mut Transaction,
    vault_id: &str,
    device_id: i64,
    changes: &[Change],
) -> ApiResult<Vec<Outcome>> {
    let mut results = Vec::with_capacity(changes.len());
    for change in changes {
        results.push(apply_change(tx, vault_id, device_id, change)?);
    }

    let blocked = |results: &[Outcome]| -> Vec<usize> {
        (0..results.len())
            .filter(|&index| matches!(results[index], Outcome::PathTaken { .. }))
            .collect()
    };
    // A path may have come free further down the list.
    loop {
        let mut progress = false;
        for index in blocked(&results) {
            let outcome = apply_change(tx, vault_id, device_id, &changes[index])?;
            progress |= matches!(outcome, Outcome::Ok { .. });
            results[index] = outcome;
        }
        if !progress {
            break;
        }
    }

    // What is left and waits only for others that wait: those trade paths.
    let mut ring = blocked(&results);
    loop {
        // Whoever waits for a file outside the ring is not part of a trade.
        loop {
            let ids: Vec<&str> = ring.iter().map(|&index| changes[index].id.as_str()).collect();
            let before = ring.len();
            ring.retain(|&index| match &results[index] {
                Outcome::PathTaken { other, .. } => ids.contains(&other.id.as_str()),
                _ => false,
            });
            if ring.len() == before {
                break;
            }
        }
        if ring.len() < 2 {
            return Ok(results);
        }

        let together = tx.savepoint()?;
        // The index allows one live file per path at any moment, so they all
        // step off their paths first.
        for &index in &ring {
            together.execute(
                "UPDATE files SET path_tag = 'moving ' || id WHERE vault_id = ?1 AND id = ?2",
                [vault_id, changes[index].id.as_str()],
            )?;
        }
        let mut outcomes = Vec::with_capacity(ring.len());
        for &index in &ring {
            outcomes.push(apply_change(&together, vault_id, device_id, &changes[index])?);
        }
        // All of them or none. One that finds its path taken even so was
        // not trading: the others try again without it.
        if outcomes.iter().all(|outcome| matches!(outcome, Outcome::Ok { .. })) {
            together.commit()?;
            for (&index, outcome) in ring.iter().zip(outcomes) {
                results[index] = outcome;
            }
            return Ok(results);
        }
        drop(together);
        let mut outcomes = outcomes.iter();
        ring.retain(|_| matches!(outcomes.next(), Some(Outcome::Ok { .. })));
    }
}

/// Applies one change inside the caller's transaction.
pub fn apply_change(tx: &Connection, vault_id: &str, device_id: i64, change: &Change) -> ApiResult<Outcome> {
    let id = change.id.clone();
    if let Err(message) = validate(change) {
        return Ok(Outcome::Invalid { id, message });
    }

    let current = find_file(tx, vault_id, &id)?;
    let current_version = current.as_ref().map_or(0, |record| record.version);
    if change.base_version != current_version {
        return Ok(Outcome::Conflict { id, current });
    }
    if current.is_none() && change.deleted {
        return Ok(Outcome::Invalid {
            id,
            message: "cannot delete a file the server does not have".into(),
        });
    }

    if let Some(blob) = &change.blob {
        let known: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM blobs WHERE vault_id = ?1 AND hash = ?2)",
            [vault_id, blob],
            |row| row.get(0),
        )?;
        if !known {
            return Ok(Outcome::Invalid {
                id,
                message: "blob has not been uploaded".into(),
            });
        }
        let other = tx
            .query_row(
                &format!(
                    "SELECT {FILE_COLUMNS} FROM files WHERE vault_id = ?1 AND path_tag = ?2 AND deleted = 0 AND id != ?3"
                ),
                [vault_id, &change.path_tag, &id],
                record_from,
            )
            .optional()?;
        if let Some(other) = other {
            return Ok(Outcome::PathTaken { id, other });
        }
    }

    let now = now_ms();
    let version = current_version + 1;
    let seq: i64 = tx.query_row(
        "UPDATE vaults SET seq = seq + 1 WHERE id = ?1 RETURNING seq",
        [vault_id],
        |row| row.get(0),
    )?;
    tx.execute(
        "INSERT INTO files (vault_id, id, version, seq, deleted, path_tag, meta, blob, size, device_id, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (vault_id, id) DO UPDATE SET
             version = excluded.version, seq = excluded.seq, deleted = excluded.deleted,
             path_tag = excluded.path_tag, meta = excluded.meta, blob = excluded.blob, size = excluded.size,
             device_id = excluded.device_id, updated_at = excluded.updated_at",
        params![
            vault_id,
            id,
            version,
            seq,
            change.deleted,
            change.path_tag,
            change.meta,
            change.blob,
            change.size,
            device_id,
            now
        ],
    )?;
    tx.execute(
        "INSERT INTO versions (vault_id, file_id, version, seq, deleted, path_tag, meta, blob, size, device_id, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![vault_id, id, version, seq, change.deleted, change.path_tag, change.meta, change.blob, change.size, device_id, now],
    )?;
    Ok(Outcome::Ok { id, version, seq })
}

/// Kept versions of one file, newest first.
pub fn list_versions(conn: &Connection, vault_id: &str, file_id: &str) -> ApiResult<Vec<FileRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {VERSION_COLUMNS} FROM versions WHERE vault_id = ?1 AND file_id = ?2 ORDER BY version DESC"
    ))?;
    let rows = statement.query_map([vault_id, file_id], record_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Deleted files of a vault, most recently deleted first.
pub fn list_deleted(conn: &Connection, vault_id: &str) -> ApiResult<Vec<FileRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {FILE_COLUMNS} FROM files WHERE vault_id = ?1 AND deleted = 1 ORDER BY seq DESC"
    ))?;
    let rows = statement.query_map([vault_id], record_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Live files of a vault, for the export command.
pub fn list_live(conn: &Connection, vault_id: &str) -> ApiResult<Vec<FileRecord>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {FILE_COLUMNS} FROM files WHERE vault_id = ?1 AND deleted = 0 ORDER BY seq"
    ))?;
    let rows = statement.query_map([vault_id], record_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// Blobs

pub fn record_blob(conn: &Connection, vault_id: &str, hash: &str, size: i64) -> ApiResult<()> {
    // Uploading again renews the time, which keeps an unused blob from being
    // cleaned up before the version that needs it is pushed.
    conn.execute(
        "INSERT INTO blobs (vault_id, hash, size, created_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (vault_id, hash) DO UPDATE SET created_at = excluded.created_at",
        params![vault_id, hash, size, now_ms()],
    )?;
    Ok(())
}

pub fn blob_known(conn: &Connection, vault_id: &str, hash: &str) -> ApiResult<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM blobs WHERE vault_id = ?1 AND hash = ?2)",
        [vault_id, hash],
        |row| row.get(0),
    )?)
}

// Shares

/// A note published as a public page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Share {
    pub id: String,
    /// Id of the note.
    pub file: String,
    pub link: String,
    /// Version of the note the page was made from. 0 while nothing is published.
    pub version: i64,
    pub digest: String,
    pub created_at: i64,
    pub updated_at: i64,
}

const SHARE_COLUMNS: &str = "id, file_id, link, version, digest, created_at, updated_at";

fn share_from(row: &Row) -> rusqlite::Result<Share> {
    Ok(Share {
        id: row.get(0)?,
        file: row.get(1)?,
        link: row.get(2)?,
        version: row.get(3)?,
        digest: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
    })
}

pub fn list_shares(conn: &Connection, vault_id: &str) -> ApiResult<Vec<Share>> {
    let mut statement = conn.prepare(&format!(
        "SELECT {SHARE_COLUMNS} FROM shares WHERE vault_id = ?1 ORDER BY created_at, id"
    ))?;
    let rows = statement.query_map([vault_id], share_from)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn find_share(conn: &Connection, vault_id: &str, file_id: &str) -> ApiResult<Option<Share>> {
    Ok(conn
        .query_row(
            &format!("SELECT {SHARE_COLUMNS} FROM shares WHERE vault_id = ?1 AND file_id = ?2"),
            [vault_id, file_id],
            share_from,
        )
        .optional()?)
}

/// Id and link of every share on the server.
pub fn all_shares(conn: &Connection) -> ApiResult<Vec<(String, String)>> {
    let mut statement = conn.prepare("SELECT id, link FROM shares")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Starts sharing a file under the given new share id. If the file is shared
/// already, that share is returned and nothing changes.
pub fn create_share(conn: &Connection, vault_id: &str, id: &str, file_id: &str, link: &str) -> ApiResult<Share> {
    if let Some(share) = find_share(conn, vault_id, file_id)? {
        return Ok(share);
    }
    match find_file(conn, vault_id, file_id)? {
        Some(file) if !file.deleted => {}
        _ => return Err(ApiError::NotFound("file")),
    }
    let taken: bool = conn.query_row("SELECT EXISTS (SELECT 1 FROM shares WHERE link = ?1)", [link], |row| {
        row.get(0)
    })?;
    if taken {
        return Err(ApiError::Conflict("this link is used by another shared note".into()));
    }
    let now = now_ms();
    conn.execute(
        "INSERT INTO shares (id, vault_id, file_id, link, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![id, vault_id, file_id, link, now],
    )?;
    Ok(find_share(conn, vault_id, file_id)?.expect("the share was just inserted"))
}

/// Records that a page was published from the given version of the note.
pub fn publish_share(conn: &Connection, id: &str, version: i64, digest: &str, now: i64) -> ApiResult<()> {
    conn.execute(
        "UPDATE shares SET version = ?2, digest = ?3, updated_at = ?4 WHERE id = ?1",
        params![id, version, digest, now],
    )?;
    Ok(())
}

pub fn delete_share(conn: &Connection, vault_id: &str, file_id: &str) -> ApiResult<Option<Share>> {
    let share = find_share(conn, vault_id, file_id)?;
    if let Some(share) = &share {
        conn.execute("DELETE FROM shares WHERE id = ?1", [&share.id])?;
    }
    Ok(share)
}

/// Ends the shares of files that are deleted: a deleted note is no longer
/// public. Returns them, for the caller to take the pages down.
pub fn drop_shares_of_deleted(conn: &Connection, vault_id: &str) -> ApiResult<Vec<Share>> {
    let shares: Vec<Share> = {
        let mut statement = conn.prepare(
            "SELECT s.id, s.file_id, s.link, s.version, s.digest, s.created_at, s.updated_at FROM shares s
             JOIN files f ON f.vault_id = s.vault_id AND f.id = s.file_id
             WHERE s.vault_id = ?1 AND f.deleted = 1",
        )?;
        statement
            .query_map([vault_id], share_from)?
            .collect::<rusqlite::Result<_>>()?
    };
    for share in &shares {
        conn.execute("DELETE FROM shares WHERE id = ?1", [&share.id])?;
    }
    Ok(shares)
}
