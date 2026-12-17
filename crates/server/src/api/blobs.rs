use axum::Json;
use axum::body::Body;
use axum::extract::Request;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;
use tower_http::services::ServeFile;

use super::vaults::check_vault_id;
use super::{AppState, Auth};
use crate::blobs::{MAX_PART_BYTES, MAX_PARTS, Stored};
use crate::error::{ApiError, ApiResult};
use crate::store::{self, Session};
use crate::util::is_hex;

fn expected_hash(headers: &HeaderMap) -> ApiResult<Option<String>> {
    match headers.get("x-blob-hash") {
        None => Ok(None),
        Some(value) => {
            let hash = value.to_str().unwrap_or_default().to_owned();
            if !is_hex(&hash, 64) {
                return Err(ApiError::bad("X-Blob-Hash must be 64 lowercase hex characters"));
            }
            Ok(Some(hash))
        }
    }
}

fn declared_size(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
}

/// How many bytes the user may still store. Also checks that the vault is theirs.
async fn room(state: &AppState, session: &Session, vault: &str) -> ApiResult<u64> {
    let (user_id, vault_id) = (session.user.id, vault.to_owned());
    let used = state
        .db
        .run(move |conn| {
            store::find_vault(conn, user_id, &vault_id)?;
            store::used_bytes(conn, user_id)
        })
        .await?;
    Ok(match session.user.quota_bytes {
        Some(quota) => u64::try_from(quota - used).unwrap_or(0),
        None => u64::MAX,
    })
}

/// Records a blob that is on disk, unless it is not the one the client meant to send.
async fn accept(state: &AppState, vault: &str, stored: Stored, expected: Option<String>) -> ApiResult<Json<Value>> {
    if expected.is_some_and(|hash| hash != stored.hash) {
        // Another upload may have stored the same bytes under this name
        // already, so only remove it if nothing refers to it.
        let (vault_id, hash) = (vault.to_owned(), stored.hash.clone());
        if !state
            .db
            .run(move |conn| store::blob_known(conn, &vault_id, &hash))
            .await?
        {
            state.blobs.remove(vault, &stored.hash).await;
        }
        return Err(ApiError::bad("the uploaded bytes do not match the hash that was given"));
    }
    let (vault_id, hash, size) = (vault.to_owned(), stored.hash.clone(), stored.size as i64);
    state
        .db
        .run(move |conn| store::record_blob(conn, &vault_id, &hash, size))
        .await?;
    Ok(Json(json!({ "hash": stored.hash, "size": stored.size })))
}

/// Stores an encrypted file. The body is the raw bytes. With an `X-Blob-Hash`
/// header the upload is rejected if its SHA-256 differs.
pub async fn upload(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    let expected = expected_hash(&headers)?;
    let declared = declared_size(&headers);
    if declared.is_some_and(|size| size > state.config.max_file_bytes) {
        return Err(ApiError::TooLarge);
    }
    let room = room(&state, &session, &vault).await?;
    if room == 0 || declared.is_some_and(|size| size > room) {
        return Err(ApiError::QuotaExceeded);
    }

    let limit = state.config.max_file_bytes.min(room);
    let stored = match state.blobs.store(&vault, body, limit).await {
        Err(ApiError::TooLarge) if room < state.config.max_file_bytes => return Err(ApiError::QuotaExceeded),
        other => other?,
    };
    accept(&state, &vault, stored, expected).await
}

// Uploads in parts, for files too large for one request through a proxy.

fn check_upload_id(id: &str) -> ApiResult<()> {
    if is_hex(id, 32) {
        Ok(())
    } else {
        Err(ApiError::NotFound("upload"))
    }
}

/// Starts an upload in parts.
pub async fn begin(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    if room(&state, &session, &vault).await? == 0 {
        return Err(ApiError::QuotaExceeded);
    }
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system random source is unavailable");
    let id = hex::encode(bytes);
    state.blobs.begin_upload(&vault, &id).await?;
    Ok(Json(json!({ "id": id, "max_part_bytes": MAX_PART_BYTES })))
}

/// The parts that have arrived, so an interrupted upload can carry on.
pub async fn parts(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, upload)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_upload_id(&upload)?;
    room(&state, &session, &vault).await?;
    let parts = state
        .blobs
        .upload_parts(&vault, &upload)
        .await?
        .ok_or(ApiError::NotFound("upload"))?;
    Ok(Json(json!({ "parts": parts })))
}

pub async fn part(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, upload, index)): Path<(String, String, u32)>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_upload_id(&upload)?;
    if index >= MAX_PARTS {
        return Err(ApiError::bad(format!("an upload has at most {MAX_PARTS} parts")));
    }
    let quota_room = room(&state, &session, &vault).await?;
    let parts = state
        .blobs
        .upload_parts(&vault, &upload)
        .await?
        .ok_or(ApiError::NotFound("upload"))?;
    // What the other parts take already. A part that is sent again is replaced.
    let others: u64 = parts
        .iter()
        .filter(|part| part.index != index)
        .map(|part| part.size)
        .sum();
    let limit = state.config.max_file_bytes.min(quota_room);
    let left = limit.saturating_sub(others);
    // Which of the two limits is the one in the way.
    let over = || {
        if quota_room < state.config.max_file_bytes {
            ApiError::QuotaExceeded
        } else {
            ApiError::TooLarge
        }
    };
    let declared = declared_size(&headers);
    if declared.is_some_and(|size| size > MAX_PART_BYTES) {
        return Err(ApiError::TooLarge);
    }
    if left == 0 || declared.is_some_and(|size| size > left) {
        return Err(over());
    }
    let stored = match state.blobs.store_part(&vault, &upload, index, body, left).await {
        Err(ApiError::TooLarge) if left < MAX_PART_BYTES => return Err(over()),
        other => other?,
    };
    Ok(Json(json!(stored)))
}

#[derive(Deserialize)]
pub struct Finish {
    /// How many parts the file has: parts 0 to this minus one are joined.
    parts: u32,
    /// SHA-256 of the whole file.
    hash: String,
}

/// Joins the parts into one stored file.
pub async fn finish(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, upload)): Path<(String, String)>,
    Json(body): Json<Finish>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_upload_id(&upload)?;
    if !is_hex(&body.hash, 64) {
        return Err(ApiError::bad("hash must be 64 lowercase hex characters"));
    }
    if body.parts == 0 || body.parts > MAX_PARTS {
        return Err(ApiError::bad(format!("parts must be between 1 and {MAX_PARTS}")));
    }
    let quota_room = room(&state, &session, &vault).await?;
    if state.blobs.upload_parts(&vault, &upload).await?.is_none() {
        return Err(ApiError::NotFound("upload"));
    }
    let limit = state.config.max_file_bytes.min(quota_room);
    let joined = state
        .blobs
        .finish_upload(&vault, &upload, body.parts, &body.hash, limit)
        .await;
    let stored = match joined {
        Err(ApiError::TooLarge) if quota_room < state.config.max_file_bytes => return Err(ApiError::QuotaExceeded),
        other => other?,
    };
    accept(&state, &vault, stored, None).await
}

/// Gives up an upload in parts.
pub async fn abandon(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, upload)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_upload_id(&upload)?;
    room(&state, &session, &vault).await?;
    state.blobs.abandon_upload(&vault, &upload).await;
    Ok(Json(json!({ "deleted": upload })))
}

pub async fn download(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, hash)): Path<(String, String)>,
    request: Request,
) -> ApiResult<Response> {
    check_vault_id(&vault)?;
    if !is_hex(&hash, 64) {
        return Err(ApiError::NotFound("blob"));
    }
    let (vault_id, blob) = (vault.clone(), hash.clone());
    let known = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault_id)?;
            store::blob_known(conn, &vault_id, &blob)
        })
        .await?;
    if !known {
        return Err(ApiError::NotFound("blob"));
    }

    // Answers ranges, so a large download can be fetched in pieces or carried on.
    let Ok(mut response) = ServeFile::new(state.blobs.path(&vault, &hash)).oneshot(request).await;
    if response.status() == StatusCode::NOT_FOUND {
        tracing::error!(vault = %vault, blob = %hash, "blob is in the database but missing on disk");
        return Err(ApiError::NotFound("blob"));
    }
    // A blob never changes: its name is the hash of its bytes.
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    Ok(response.map(Body::new))
}
