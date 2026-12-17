use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;

use super::AppState;
use crate::error::ApiError;
use crate::store::{self, Session};
use crate::util::sha256_hex;

/// The signed-in device of a request. Rejects the request if the bearer token
/// is missing, unknown or revoked.
pub struct Auth(pub Session);

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthorized)?;
        session(state, token).await.map(Auth)
    }
}

pub async fn session(state: &AppState, token: &str) -> Result<Session, ApiError> {
    let hash = sha256_hex(token.trim().as_bytes());
    state
        .db
        .run(move |conn| store::session_for_token(conn, &hash))
        .await?
        .ok_or(ApiError::Unauthorized)
}
