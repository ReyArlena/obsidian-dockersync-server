use axum::Json;
use axum::extract::{Path, Query, State};
use rusqlite::TransactionBehavior;
use serde::Deserialize;
use serde_json::{Value, json};

use super::vaults::check_vault_id;
use super::{AppState, Auth};
use crate::error::{ApiError, ApiResult};
use crate::hub::Event;
use crate::store::{self, Change, Changes, Outcome};
use crate::util::is_hex;

const MAX_PAGE: i64 = 1000;
const MAX_BATCH: usize = 500;

#[derive(Deserialize)]
pub struct ChangesQuery {
    #[serde(default)]
    since: i64,
    limit: Option<i64>,
}

pub async fn changes(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
    Query(query): Query<ChangesQuery>,
) -> ApiResult<Json<Changes>> {
    check_vault_id(&vault)?;
    let since = query.since.max(0);
    let limit = query.limit.unwrap_or(MAX_PAGE).clamp(1, MAX_PAGE);
    let changes = state
        .db
        .run(move |conn| {
            let vault = store::find_vault(conn, session.user.id, &vault)?;
            store::changes_since(conn, &vault, session.device_id, since, limit)
        })
        .await?;
    Ok(Json(changes))
}

#[derive(Deserialize)]
pub struct Batch {
    changes: Vec<Change>,
}

/// Applies a list of changes. Each one is accepted or rejected on its own.
pub async fn batch(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
    Json(body): Json<Batch>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    if body.changes.len() > MAX_BATCH {
        return Err(ApiError::bad(format!("at most {MAX_BATCH} changes per request")));
    }
    let vault_id = vault.clone();
    let (results, seq, unshared) = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault_id)?;
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut results = Vec::with_capacity(body.changes.len());
            for change in &body.changes {
                results.push(store::apply_change(&tx, &vault_id, session.device_id, change)?);
            }
            let unshared = if body.changes.iter().any(|change| change.deleted) {
                store::drop_shares_of_deleted(&tx, &vault_id)?
            } else {
                Vec::new()
            };
            let seq: i64 = tx.query_row("SELECT seq FROM vaults WHERE id = ?1", [&vault_id], |row| row.get(0))?;
            tx.commit()?;
            Ok((results, seq, unshared))
        })
        .await?;

    if results.iter().any(|outcome| matches!(outcome, Outcome::Ok { .. })) {
        state.hub.publish(&vault, Event::Change { seq });
    }
    // A deleted note is no longer public.
    for share in &unshared {
        if let Err(error) = state.shares.remove(&share.id, &share.link).await {
            tracing::error!(share = %share.id, "could not take down a shared page: {error}");
        }
    }
    if !unshared.is_empty() {
        state.hub.publish(&vault, Event::Shares);
    }
    Ok(Json(json!({ "results": results, "seq": seq })))
}

pub async fn versions(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path((vault, file)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    if !is_hex(&file, 32) {
        return Err(ApiError::NotFound("file"));
    }
    let versions = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault)?;
            store::list_versions(conn, &vault, &file)
        })
        .await?;
    if versions.is_empty() {
        return Err(ApiError::NotFound("file"));
    }
    Ok(Json(json!({ "versions": versions })))
}

pub async fn deleted(
    State(state): State<AppState>,
    Auth(session): Auth,
    Path(vault): Path<String>,
) -> ApiResult<Json<Value>> {
    check_vault_id(&vault)?;
    let files = state
        .db
        .run(move |conn| {
            store::find_vault(conn, session.user.id, &vault)?;
            store::list_deleted(conn, &vault)
        })
        .await?;
    Ok(Json(json!({ "files": files })))
}
