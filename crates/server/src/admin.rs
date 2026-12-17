//! What the `user` commands do. They work on the database directly, also while
//! the server is running.

use crate::blobs::BlobStore;
use crate::db::Db;
use crate::error::{ApiError, ApiResult};
use crate::share::store::ShareStore;
use crate::store::{self, Device, User, UserSummary};
use crate::util::{new_secret, sha256_hex};

const ACCOUNT_KEY_PREFIX: &str = "dsk_";

fn user(db: &Db, name: &str) -> ApiResult<User> {
    let name = name.trim().to_lowercase();
    db.run_blocking(|conn| store::find_user(conn, &name))?
        .ok_or(ApiError::NotFound("user"))
}

/// Creates a user and returns the account key. It is shown once: only its hash is stored.
pub fn add_user(db: &Db, name: &str, quota_bytes: Option<i64>) -> ApiResult<String> {
    let name = name.trim().to_lowercase();
    let key = new_secret(ACCOUNT_KEY_PREFIX);
    let hash = sha256_hex(key.as_bytes());
    db.run_blocking(|conn| store::create_user(conn, &name, &hash, quota_bytes))?;
    Ok(key)
}

/// Replaces the account key. Devices that are signed in stay signed in.
pub fn reset_key(db: &Db, name: &str) -> ApiResult<String> {
    let user = user(db, name)?;
    let key = new_secret(ACCOUNT_KEY_PREFIX);
    let hash = sha256_hex(key.as_bytes());
    db.run_blocking(|conn| store::set_account_key(conn, user.id, &hash))?;
    Ok(key)
}

pub fn set_quota(db: &Db, name: &str, quota_bytes: Option<i64>) -> ApiResult<()> {
    let user = user(db, name)?;
    db.run_blocking(|conn| store::set_quota(conn, user.id, quota_bytes))
}

pub fn list_users(db: &Db) -> ApiResult<Vec<UserSummary>> {
    db.run_blocking(|conn| store::list_users(conn))
}

/// Removes a user with all vaults, devices, stored files and shared pages.
pub fn remove_user(db: &Db, blobs: &BlobStore, shares: &ShareStore, name: &str) -> ApiResult<usize> {
    let user = user(db, name)?;
    let left = db.run_blocking(|conn| store::delete_user(conn, user.id))?;
    for share in &left.shares {
        shares.remove_blocking(&share.id, &share.link)?;
    }
    for vault in &left.vaults {
        blobs.remove_vault(vault)?;
    }
    Ok(left.vaults.len())
}

pub fn list_devices(db: &Db, name: &str) -> ApiResult<Vec<Device>> {
    let user = user(db, name)?;
    db.run_blocking(|conn| store::list_devices(conn, user.id, true))
}

/// Revokes one device of a user, or all with `None`. Returns how many.
pub fn revoke_devices(db: &Db, name: &str, device_id: Option<i64>) -> ApiResult<usize> {
    let user = user(db, name)?;
    db.run_blocking(|conn| store::revoke_devices(conn, user.id, device_id))
}
