use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, Auth};
use crate::error::{ApiError, ApiResult};
use crate::store;
use crate::util::{new_secret, sha256_hex};

#[derive(Deserialize)]
pub struct Register {
    user: String,
    account_key: String,
    device_name: String,
    /// Sign in even if another device of the user has this name.
    #[serde(default)]
    allow_same_name: bool,
}

enum SignIn {
    WrongKey,
    NameTaken,
    Done(store::User, i64),
}

/// Signs a device in with the user's account key and gives it its own token.
pub async fn register(State(state): State<AppState>, Json(body): Json<Register>) -> ApiResult<Json<Value>> {
    let name = body.user.trim().to_lowercase();
    let device_name = body.device_name.trim().to_owned();
    if device_name.is_empty() || device_name.chars().count() > 64 {
        return Err(ApiError::bad("device_name must be 1 to 64 characters"));
    }
    // One limiter entry for all names that cannot exist.
    let limit_key = if store::valid_user_name(&name) {
        name.clone()
    } else {
        String::new()
    };
    if let Err(lock) = state.limiter.attempt(&limit_key) {
        return Err(ApiError::RateLimited(lock));
    }

    let key_hash = sha256_hex(body.account_key.trim().as_bytes());
    let token = new_secret("dsd_");
    let token_hash = sha256_hex(token.as_bytes());
    let lookup = name.clone();
    let allow_same_name = body.allow_same_name;
    let outcome = state
        .db
        .run(move |conn| {
            let Some(user) = store::check_account_key(conn, &lookup, &key_hash)? else {
                return Ok(SignIn::WrongKey);
            };
            // Only said to somebody who has the key.
            if !allow_same_name && store::device_name_taken(conn, user.id, &device_name)? {
                return Ok(SignIn::NameTaken);
            }
            let device_id = store::create_device(conn, user.id, &device_name, &token_hash)?;
            Ok(SignIn::Done(user, device_id))
        })
        .await?;

    let (user, device_id) = match outcome {
        // The limiter counted this try as wrong when it let it through.
        SignIn::WrongKey => return Err(ApiError::BadCredentials),
        SignIn::NameTaken => {
            state.limiter.succeeded(&limit_key);
            return Err(ApiError::DeviceNameTaken);
        }
        SignIn::Done(user, device_id) => (user, device_id),
    };
    state.limiter.succeeded(&limit_key);
    tracing::info!(user = %user.name, device = device_id, "device signed in");
    Ok(Json(
        json!({ "user": user.name, "device_id": device_id, "token": token }),
    ))
}

pub async fn me(State(state): State<AppState>, Auth(session): Auth) -> ApiResult<Json<Value>> {
    let user_id = session.user.id;
    let used = state.db.run(move |conn| store::used_bytes(conn, user_id)).await?;
    Ok(Json(json!({
        "user": session.user.name,
        "device_id": session.device_id,
        "used_bytes": used,
        "quota_bytes": session.user.quota_bytes,
        "max_file_bytes": state.config.max_file_bytes,
        "history_days_max": state.config.history_days_max,
        "share_url": state.config.share_url,
    })))
}

pub async fn list(State(state): State<AppState>, Auth(session): Auth) -> ApiResult<Json<Value>> {
    let devices = state
        .db
        // Signed-out devices too: the history of a file names the device of each version.
        .run(move |conn| store::list_devices(conn, session.user.id, true))
        .await?;
    Ok(Json(json!({ "devices": devices, "current": session.device_id })))
}

/// Revokes a device of the same user. A device may revoke itself (sign out).
pub async fn revoke(State(state): State<AppState>, Auth(session): Auth, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let revoked = state
        .db
        .run(move |conn| store::revoke_devices(conn, session.user.id, Some(id)))
        .await?;
    if revoked == 0 {
        return Err(ApiError::NotFound("device"));
    }
    Ok(Json(json!({ "revoked": id })))
}
