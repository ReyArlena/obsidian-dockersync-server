use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, Auth};
use crate::error::{ApiError, ApiResult};
use crate::store::{self, Vault};
use crate::util::is_hex;

const MAX_ENVELOPE_BYTES: usize = 4 * 1024;

fn check_label(label: &str) -> ApiResult<String> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 100 {
        return Err(ApiError::bad("label must be 1 to 100 characters"));
    }
    Ok(label.to_owned())
}

/// The envelope is opaque to the server. It only has to be a JSON object of a sane size.
fn check_envelope(envelope: &Value) -> ApiResult<String> {
    let text = envelope.to_string();
    if !envelope.is_object() || text.len() > MAX_ENVELOPE_BYTES {
        return Err(ApiError::bad("envelope must be a JSON object of at most 4 KiB"));
    }
    Ok(text)
}

fn check_history_days(state: &AppState, days: i64) -> ApiResult<i64> {
    let max = i64::from(state.config.history_days_max);
    if !(0..=max).contains(&days) {
        return Err(ApiError::bad(format!("history_days must be between 0 and {max}")));
    }
    Ok(days)
}

pub fn check_vault_id(id: &str) -> ApiResult<()> {
    if is_hex(id, 32) {
        Ok(())
    } else {
        Err(ApiError::NotFound("vault"))
    }
}

#[derive(Deserialize)]
pub struct Create {
    id: String,
    label: String,
    envelope: Value,
}

pub async fn create(
    State(state): State<AppState>,
    Auth(session): Auth,
    Json(body): Json<Create>,
) -> ApiResult<Json<Vault>> {
    if !is_hex(&body.id, 32) {
        return Err(ApiError::bad("id must be 32 lowercase hex characters"));
    }
    let label = check_label(&body.label)?;
    let envelope = check_envelope(&body.envelope)?;
    let history_days = i64::from(state.config.history_days);
    let vault = state
        .db
        .run(move |conn| store::create_vault(conn, session.user.id, &body.id, &label, &envelope, history_days))
        .await?;
    tracing::info!(user = %session.user.name, vault = %vault.id, "vault created");
    Ok(Json(vault))
}

pub async fn list(State(state): State<AppState>, Auth(session): Auth) -> ApiResult<Json<Value>> {
    let vaults = state
        .db
        .run(move |conn| store::list_vaults(conn, session.user.id))
        .await?;
    Ok(Json(json!({ "vaults": vaults })))
}

pub async fn show(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
) -> ApiResult<Json<Vault>> {
    check_vault_id(&vault)?;
    Ok(Json(
        state
            .db
            .run(move |conn| store::find_vault(conn, session.user.id, &vault))
            .await?,
    ))
}

#[derive(Deserialize)]
pub struct Update {
    label: Option<String>,
    history_days: Option<i64>,
}

pub async fn update(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
    Json(body): Json<Update>,
) -> ApiResult<Json<Vault>> {
    check_vault_id(&vault)?;
    let label = body.label.as_deref().map(check_label).transpose()?;
    let history_days = body
        .history_days
        .map(|days| check_history_days(&state, days))
        .transpose()?;
    let updated = state
        .db
        .run(move |conn| store::update_vault(conn, session.user.id, &vault, label.as_deref(), history_days, None))
        .await?;
    Ok(Json(updated))
}

pub async fn delete(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    let id = vault.clone();
    let shares = state
        .db
        .run(move |conn| store::delete_vault(conn, session.user.id, &id))
        .await?;
    for share in &shares {
        state.shares.remove(&share.id, &share.link).await?;
    }
    let blobs = state.blobs.clone();
    let id = vault.clone();
    tokio::task::spawn_blocking(move || blobs.remove_vault(&id))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))??;
    tracing::info!(user = %session.user.name, vault = %vault, "vault deleted");
    Ok(Json(json!({ "deleted": vault })))
}

pub async fn key(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    let text = state
        .db
        .run(move |conn| store::vault_envelope(conn, session.user.id, &vault))
        .await?;
    let envelope: Value =
        serde_json::from_str(&text).map_err(|e| ApiError::Internal(format!("stored envelope: {e}")))?;
    Ok(Json(json!({ "envelope": envelope })))
}

#[derive(Deserialize)]
pub struct SetKey {
    envelope: Value,
}

/// Replaces the envelope, when the owner changes the passphrase.
pub async fn set_key(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
    Json(body): Json<SetKey>,
) -> ApiResult<Json<Vault>> {
    check_vault_id(&vault)?;
    let envelope = check_envelope(&body.envelope)?;
    let updated = state
        .db
        .run(move |conn| store::update_vault(conn, session.user.id, &vault, None, None, Some(&envelope)))
        .await?;
    Ok(Json(updated))
}
