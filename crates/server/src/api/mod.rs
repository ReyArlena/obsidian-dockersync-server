//! The sync API, version 1. Described in `docs/PROTOCOL.md`.

mod auth;
mod blobs;
mod devices;
mod files;
mod live;
mod shares;
mod vaults;

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderName, Method, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower_http::cors::{Any, CorsLayer};
use tower_http::timeout::{RequestBodyTimeoutLayer, TimeoutLayer};

use crate::blobs::BlobStore;
use crate::config::Config;
use crate::db::Db;
use crate::hub::Hub;
use crate::limiter::Limiter;
use crate::share::store::ShareStore;

pub use auth::Auth;

/// Oldest and newest protocol version this server speaks.
pub const PROTOCOL_MIN: u32 = 1;
pub const PROTOCOL_MAX: u32 = 1;

const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Db,
    pub blobs: BlobStore,
    pub shares: ShareStore,
    pub hub: Hub,
    pub limiter: Arc<Limiter>,
    /// One permit for each live connection that has not signed in yet.
    pub live_waiting: Arc<Semaphore>,
}

impl AppState {
    pub fn new(config: Config, db: Db) -> Self {
        let blobs = BlobStore::new(&config.data_dir);
        let shares = ShareStore::new(&config.data_dir);
        let live_waiting = Arc::new(Semaphore::new(config.limits.max_live_waiting));
        Self {
            config: Arc::new(config),
            db,
            blobs,
            shares,
            hub: Hub::default(),
            limiter: Arc::default(),
            live_waiting,
        }
    }
}

pub fn router(state: AppState) -> Router {
    // Requests carry a bearer token, never cookies, so any origin may call the
    // API. Obsidian uses a different origin on every platform.
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::PATCH, Method::DELETE])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            HeaderName::from_static("x-blob-hash"),
        ])
        .max_age(std::time::Duration::from_secs(24 * 60 * 60));
    let limits = &state.config.limits;
    // Nobody can keep a request open by sending its body a byte at a time.
    // This is the only limit on a request that comes without a token.
    let in_time = TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, limits.request_timeout);
    // An upload takes as long as the file needs, but it has to keep coming.
    let moving = RequestBodyTimeoutLayer::new(limits.upload_idle_timeout);

    let api = Router::new()
        .route("/info", get(info))
        .route("/devices", post(devices::register).get(devices::list))
        .route("/devices/{id}", axum::routing::delete(devices::revoke))
        .route("/me", get(devices::me))
        .route("/vaults", post(vaults::create).get(vaults::list))
        .route(
            "/vaults/{vault}",
            get(vaults::show).patch(vaults::update).delete(vaults::delete),
        )
        .route("/vaults/{vault}/key", get(vaults::key).put(vaults::set_key))
        .route("/vaults/{vault}/changes", get(files::changes))
        .route("/vaults/{vault}/batch", post(files::batch))
        .route("/vaults/{vault}/deleted", get(files::deleted))
        .route("/vaults/{vault}/files/{file}/versions", get(files::versions))
        .route("/vaults/{vault}/blobs/{hash}", get(blobs::download))
        .route("/vaults/{vault}/live", get(live::connect))
        .route("/vaults/{vault}/shares", get(shares::list).post(shares::create))
        .route(
            "/vaults/{vault}/shares/{file}",
            get(shares::show).put(shares::publish).delete(shares::remove),
        )
        .layer(DefaultBodyLimit::max(MAX_JSON_BYTES))
        .layer(in_time)
        // Uploads are streamed to disk and limited there. Putting the parts
        // of a large file together can take a while too.
        .merge(
            Router::new()
                .route(
                    "/vaults/{vault}/blobs",
                    post(blobs::upload).layer(DefaultBodyLimit::disable()),
                )
                .route("/vaults/{vault}/uploads", post(blobs::begin))
                .route(
                    "/vaults/{vault}/uploads/{upload}",
                    get(blobs::parts).post(blobs::finish).delete(blobs::abandon),
                )
                .route(
                    "/vaults/{vault}/uploads/{upload}/{index}",
                    axum::routing::put(blobs::part).layer(DefaultBodyLimit::disable()),
                )
                .route(
                    "/vaults/{vault}/shares/{file}/assets/{name}",
                    axum::routing::put(shares::upload_asset).layer(DefaultBodyLimit::disable()),
                )
                .layer(moving),
        );

    Router::new().nest("/api/v1", api).layer(cors).with_state(state)
}

async fn info() -> Json<Value> {
    Json(json!({
        "name": "dockersync",
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": { "min": PROTOCOL_MIN, "max": PROTOCOL_MAX },
    }))
}
