use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio_util::io::ReaderStream;

use super::vaults::check_vault_id;
use super::{AppState, Auth};
use crate::error::{ApiError, ApiResult};
use crate::store;
use crate::util::is_hex;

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
    let expected = match headers.get("x-blob-hash") {
        None => None,
        Some(value) => {
            let hash = value.to_str().unwrap_or_default().to_owned();
            if !is_hex(&hash, 64) {
                return Err(ApiError::bad("X-Blob-Hash must be 64 lowercase hex characters"));
            }
            Some(hash)
        }
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|size| size > state.config.max_file_bytes) {
        return Err(ApiError::TooLarge);
    }

    let user = session.user.clone();
    let vault_id = vault.clone();
    let used = state
        .db
        .run(move |conn| {
            store::find_vault(conn, user.id, &vault_id)?;
            store::used_bytes(conn, user.id)
        })
        .await?;
    let room = match session.user.quota_bytes {
        Some(quota) => u64::try_from(quota - used).unwrap_or(0),
        None => u64::MAX,
    };
    if room == 0 || declared.is_some_and(|size| size > room) {
        return Err(ApiError::QuotaExceeded);
    }

    let limit = state.config.max_file_bytes.min(room);
    let stored = match state.blobs.store(&vault, body, limit).await {
        Err(ApiError::TooLarge) if room < state.config.max_file_bytes => return Err(ApiError::QuotaExceeded),
        other => other?,
    };
    if expected.is_some_and(|hash| hash != stored.hash) {
        // Another upload may have stored the same bytes under this name
        // already, so only remove it if nothing refers to it.
        let (vault_id, hash) = (vault.clone(), stored.hash.clone());
        if !state
            .db
            .run(move |conn| store::blob_known(conn, &vault_id, &hash))
            .await?
        {
            state.blobs.remove(&vault, &stored.hash).await;
        }
        return Err(ApiError::bad("the uploaded bytes do not match X-Blob-Hash"));
    }

    let (vault_id, hash, size) = (vault.clone(), stored.hash.clone(), stored.size as i64);
    state
        .db
        .run(move |conn| store::record_blob(conn, &vault_id, &hash, size))
        .await?;
    Ok(Json(json!({ "hash": stored.hash, "size": stored.size })))
}

pub async fn download(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, hash)): Path<(String, String)>,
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

    let file = match tokio::fs::File::open(state.blobs.path(&vault, &hash)).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::error!(vault = %vault, blob = %hash, "blob is in the database but missing on disk");
            return Err(ApiError::NotFound("blob"));
        }
        Err(error) => return Err(error.into()),
    };
    let size = file.metadata().await?.len();
    let headers = [
        (CONTENT_TYPE, "application/octet-stream".to_owned()),
        (CONTENT_LENGTH, size.to_string()),
        // A blob never changes: its name is the hash of its bytes.
        (CACHE_CONTROL, "private, max-age=31536000, immutable".to_owned()),
    ];
    Ok((StatusCode::OK, headers, Body::from_stream(ReaderStream::new(file))).into_response())
}
