//! Publishing notes as public pages. The pages are plain, not encrypted:
//! the device renders the note and uploads the result.

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::http::header::CONTENT_LENGTH;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use serde_json::{Value, json};

use super::vaults::check_vault_id;
use super::{AppState, Auth};
use crate::error::{ApiError, ApiResult};
use crate::hub::Event;
use crate::share::{Meta, valid_asset_name, valid_link};
use crate::store::{self, Share};
use crate::util::{is_hex, now_ms};

const MAX_TITLE_CHARS: usize = 300;
const MAX_ASSETS: usize = 500;
const MAX_DIGEST_LEN: usize = 64;

/// The public address of sharing, or an error if it is switched off.
fn base_url(state: &AppState) -> ApiResult<&str> {
    state.config.share_url.as_deref().ok_or(ApiError::SharingOff)
}

fn check_file_id(file: &str) -> ApiResult<()> {
    if is_hex(file, 32) {
        Ok(())
    } else {
        Err(ApiError::NotFound("file"))
    }
}

fn describe(share: &Share, base: &str) -> Value {
    json!({
        "id": share.id,
        "file": share.file,
        "link": share.link,
        "version": share.version,
        "digest": share.digest,
        "created_at": share.created_at,
        "updated_at": share.updated_at,
        "url": format!("{base}/{}", share.id),
    })
}

fn new_share_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the system random source is unavailable");
    URL_SAFE_NO_PAD.encode(bytes)
}

pub async fn list(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    let base = base_url(&state)?;
    let shares = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault)?;
            store::list_shares(conn, &vault)
        })
        .await?;
    let shares: Vec<Value> = shares.iter().map(|share| describe(share, base)).collect();
    Ok(Json(json!({ "shares": shares })))
}

async fn find(state: &AppState, user_id: i64, vault: &str, file: &str) -> ApiResult<Share> {
    let (vault, file) = (vault.to_owned(), file.to_owned());
    state
        .db
        .run(move |conn| {
            store::find_vault(conn, user_id, &vault)?;
            store::find_share(conn, &vault, &file)
        })
        .await?
        .ok_or(ApiError::NotFound("share"))
}

/// One share, with the names of the embedded files it already has.
pub async fn show(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, file)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_file_id(&file)?;
    let base = base_url(&state)?;
    let share = find(&state, session.user.id, &vault, &file).await?;
    let mut body = describe(&share, base);
    body["assets"] = json!(state.shares.assets(&share.id).await?);
    Ok(Json(body))
}

#[derive(Deserialize)]
pub struct Create {
    file: String,
    link: String,
}

/// Starts sharing a note. Nothing is public until a page is published. Asking
/// again for a note that is shared returns the share it has.
pub async fn create(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
    Json(body): Json<Create>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    let base = base_url(&state)?;
    if !is_hex(&body.file, 32) {
        return Err(ApiError::bad("file must be 32 lowercase hex characters"));
    }
    if !valid_link(&body.link) {
        return Err(ApiError::bad("link must be 32 lowercase hex characters"));
    }
    let id = new_share_id();
    let (vault_id, new_id) = (vault.clone(), id.clone());
    let share = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault_id)?;
            store::create_share(conn, &vault_id, &new_id, &body.file, &body.link)
        })
        .await?;
    if share.id == id {
        state.shares.create(&share.id, &share.link).await?;
        state.hub.publish(&vault, Event::Shares);
        tracing::info!(user = %session.user.name, share = %share.id, "note shared");
    }
    let mut answer = describe(&share, base);
    answer["assets"] = json!(state.shares.assets(&share.id).await?);
    Ok(Json(answer))
}

/// Stores a file a page embeds. The body is the raw bytes.
pub async fn upload_asset(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, file, name)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_file_id(&file)?;
    base_url(&state)?;
    if !valid_asset_name(&name) {
        return Err(ApiError::bad(
            "the name must be 32 lowercase hex characters and the extension of a picture, sound, video or PDF",
        ));
    }
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|size| size > state.config.max_file_bytes) {
        return Err(ApiError::TooLarge);
    }
    let share = find(&state, session.user.id, &vault, &file).await?;
    if state.shares.assets(&share.id).await?.len() >= MAX_ASSETS {
        return Err(ApiError::bad(format!("a page can embed at most {MAX_ASSETS} files")));
    }
    let size = state
        .shares
        .put_asset(&share.id, &name, body, state.config.max_file_bytes)
        .await?;
    Ok(Json(json!({ "name": name, "size": size })))
}

#[derive(Deserialize)]
pub struct Publish {
    /// Version of the note the page was made from.
    version: i64,
    title: String,
    /// The note as an HTML fragment.
    html: String,
    /// Names of the embedded files the page uses. All others are removed.
    #[serde(default)]
    assets: Vec<String>,
    #[serde(default)]
    digest: String,
}

/// Publishes or replaces the page of a share.
pub async fn publish(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, file)): Path<(String, String)>,
    Json(body): Json<Publish>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_file_id(&file)?;
    let base = base_url(&state)?;
    let title = body.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err(ApiError::bad(format!(
            "title must be 1 to {MAX_TITLE_CHARS} characters"
        )));
    }
    if body.version < 1 {
        return Err(ApiError::bad("version must be at least 1"));
    }
    if body.assets.len() > MAX_ASSETS || !body.assets.iter().all(|name| valid_asset_name(name)) {
        return Err(ApiError::bad("assets must be a list of uploaded file names"));
    }
    if body.digest.len() > MAX_DIGEST_LEN || !body.digest.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(ApiError::bad("digest must be at most 64 letters and digits"));
    }

    let share = find(&state, session.user.id, &vault, &file).await?;
    // A device that was slow to render must not replace a newer page.
    if body.version < share.version {
        return Err(ApiError::Conflict(
            "a newer version of this note is already published".into(),
        ));
    }
    let now = now_ms();
    let meta = Meta {
        title: title.to_owned(),
        version: body.version,
        updated: now,
    };
    state.shares.publish(&share.id, &meta, &body.html, &body.assets).await?;

    let (vault_id, file_id, share_id) = (vault.clone(), file.clone(), share.id.clone());
    let saved = state
        .db
        .run(move |conn| {
            store::publish_share(conn, &share_id, body.version, &body.digest, now)?;
            store::find_share(conn, &vault_id, &file_id)
        })
        .await?;
    let Some(saved) = saved else {
        // Unshared while the page was being written.
        state.shares.remove(&share.id, &share.link).await?;
        return Err(ApiError::NotFound("share"));
    };
    state.hub.publish(&vault, Event::Shares);
    Ok(Json(describe(&saved, base)))
}

/// Stops sharing a note and takes its page down.
pub async fn remove(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, file)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    check_file_id(&file)?;
    base_url(&state)?;
    let (vault_id, file_id) = (vault.clone(), file.clone());
    let share = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault_id)?;
            store::delete_share(conn, &vault_id, &file_id)
        })
        .await?
        .ok_or(ApiError::NotFound("share"))?;
    state.shares.remove(&share.id, &share.link).await?;
    state.hub.publish(&vault, Event::Shares);
    tracing::info!(user = %session.user.name, share = %share.id, "note unshared");
    Ok(Json(json!({ "deleted": share.id })))
}
