//! WebSocket that tells a device when its vault changes.
//!
//! Browsers cannot send headers with a WebSocket, and a token does not belong
//! in a URL, so the first message from the client carries the token.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::broadcast::error::RecvError;

use super::vaults::check_vault_id;
use super::{AppState, auth};
use crate::error::{ApiError, ApiResult};
use crate::hub::Event;
use crate::store;

/// Below the 100 seconds after which proxies drop a silent connection.
const PING_EVERY: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Auth { token: String },
    Ping,
}

pub async fn connect(
    State(state): State<AppState>,
    Path(vault): Path<String>,
    upgrade: WebSocketUpgrade,
) -> ApiResult<Response> {
    check_vault_id(&vault)?;
    // A connection can be opened without a token, so only so many may be
    // waiting to sign in at once. Held until this one has, or is closed.
    let waiting = state
        .live_waiting
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::Busy)?;
    Ok(upgrade.max_message_size(4096).on_upgrade(move |socket| async move {
        if let Err(reason) = run(socket, state, vault, waiting).await {
            tracing::debug!("live connection closed: {reason}");
        }
    }))
}

async fn send(socket: &mut WebSocket, value: serde_json::Value) -> Result<(), String> {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .map_err(|e| e.to_string())
}

async fn run(
    mut socket: WebSocket,
    state: AppState,
    vault_id: String,
    waiting: OwnedSemaphorePermit,
) -> Result<(), String> {
    let first = tokio::time::timeout(state.config.limits.live_auth_timeout, socket.recv())
        .await
        .map_err(|_| "no auth message")?;
    let token = match first {
        Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
            Ok(ClientMessage::Auth { token }) => token,
            _ => return Err("first message was not auth".into()),
        },
        _ => return Err("closed before auth".into()),
    };

    let session = match auth::session(&state, &token).await {
        Ok(session) => session,
        Err(error) => {
            let _ = send(
                &mut socket,
                json!({ "type": "error", "code": "unauthorized", "message": error.to_string() }),
            )
            .await;
            return Err("bad token".into());
        }
    };
    drop(waiting);
    let user_id = session.user.id;
    let id = vault_id.clone();
    // Subscribe before reading the sequence number, so no change is missed in between.
    let mut events = state.hub.subscribe(&vault_id);
    let vault = match state.db.run(move |conn| store::find_vault(conn, user_id, &id)).await {
        Ok(vault) => vault,
        Err(error) => {
            let _ = send(
                &mut socket,
                json!({ "type": "error", "code": "not_found", "message": error.to_string() }),
            )
            .await;
            return Err("unknown vault".into());
        }
    };
    send(&mut socket, json!({ "type": "ready", "seq": vault.seq })).await?;

    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(Event::Change { seq }) => send(&mut socket, json!({ "type": "change", "seq": seq })).await?,
                Ok(Event::Shares) => send(&mut socket, json!({ "type": "shares" })).await?,
                // Too slow to keep up: the newest state is all that matters.
                Err(RecvError::Lagged(_)) => send(&mut socket, json!({ "type": "change", "seq": null })).await?,
                Err(RecvError::Closed) => return Ok(()),
            },
            _ = ping.tick() => {
                // Also the moment to notice that the device was revoked.
                if auth::session(&state, &token).await.is_err() {
                    let _ = send(&mut socket, json!({ "type": "error", "code": "unauthorized", "message": "revoked" })).await;
                    return Err("device revoked".into());
                }
                socket.send(Message::Ping(Vec::new().into())).await.map_err(|e| e.to_string())?;
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => {
                    if let Ok(ClientMessage::Ping) = serde_json::from_str(&text) {
                        send(&mut socket, json!({ "type": "pong" })).await?;
                    }
                }
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error.to_string()),
            },
        }
    }
}
