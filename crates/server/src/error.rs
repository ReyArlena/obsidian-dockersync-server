use std::time::Duration;

use axum::Json;
use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// An error answered to a client as `{"error": {"code", "message"}}`.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("sign in again: the device token is missing, wrong or revoked")]
    Unauthorized,
    #[error("wrong user name or account key")]
    BadCredentials,
    #[error("too many wrong account keys, try again in {}", wait(*.0))]
    RateLimited(Duration),
    #[error("another device of this user is signed in with this name")]
    DeviceNameTaken,
    #[error("the server is busy, try again in a moment")]
    Busy,
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error("the file is larger than this server allows")]
    TooLarge,
    #[error("the storage limit of this account is reached")]
    QuotaExceeded,
    #[error("sharing is not set up on this server")]
    SharingOff,
    #[error("internal error")]
    Internal(String),
}

impl ApiError {
    pub fn bad(message: impl Into<String>) -> Self {
        Self::BadRequest(message.into())
    }

    fn status(&self) -> StatusCode {
        match self {
            Self::Unauthorized | Self::BadCredentials => StatusCode::UNAUTHORIZED,
            Self::RateLimited(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::DeviceNameTaken => StatusCode::CONFLICT,
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
            Self::NotFound(_) | Self::SharingOff => StatusCode::NOT_FOUND,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::QuotaExceeded => StatusCode::INSUFFICIENT_STORAGE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::BadCredentials => "bad_credentials",
            Self::RateLimited(_) => "rate_limited",
            Self::DeviceNameTaken => "device_name_taken",
            Self::Busy => "busy",
            Self::NotFound(_) => "not_found",
            Self::BadRequest(_) => "bad_request",
            Self::Conflict(_) => "conflict",
            Self::TooLarge => "too_large",
            Self::QuotaExceeded => "quota_exceeded",
            Self::SharingOff => "sharing_off",
            Self::Internal(_) => "internal",
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let Self::Internal(detail) = &self {
            tracing::error!("internal error: {detail}");
        }
        let mut error = json!({ "code": self.code(), "message": self.to_string() });
        let Self::RateLimited(lock) = &self else {
            return (self.status(), Json(json!({ "error": error }))).into_response();
        };
        let seconds = whole_seconds(*lock);
        error["retry_after"] = json!(seconds);
        let headers = [(RETRY_AFTER, seconds.to_string())];
        (self.status(), headers, Json(json!({ "error": error }))).into_response()
    }
}

/// A wait in whole seconds, rounded up so that it is over when they are.
fn whole_seconds(wait: Duration) -> u64 {
    wait.as_secs() + u64::from(wait.subsec_nanos() > 0)
}

/// A wait as people say it: "40 seconds", "1 minute", "16 minutes".
fn wait(wait: Duration) -> String {
    let seconds = whole_seconds(wait).max(1);
    let (count, unit) = if seconds < 60 {
        (seconds, "second")
    } else {
        (seconds.div_ceil(60), "minute")
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Internal(format!("database: {error}"))
    }
}

impl From<std::io::Error> for ApiError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(format!("io: {error}"))
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_are_said_in_seconds_or_minutes() {
        assert_eq!(wait(Duration::from_millis(200)), "1 second");
        assert_eq!(wait(Duration::from_secs(40)), "40 seconds");
        assert_eq!(wait(Duration::from_secs(60)), "1 minute");
        assert_eq!(wait(Duration::from_millis(60_001)), "2 minutes");
        assert_eq!(wait(Duration::from_secs(3600)), "60 minutes");
    }
}
