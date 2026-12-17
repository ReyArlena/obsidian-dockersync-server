//! Server for the Docker Sync plugin for Obsidian.

pub mod admin;
pub mod api;
pub mod blobs;
pub mod check;
pub mod config;
pub mod db;
pub mod error;
pub mod export;
pub mod hub;
pub mod limiter;
pub mod prune;
pub mod store;
pub mod util;

use std::future::Future;
use std::net::SocketAddr;

use tokio::net::TcpListener;

use crate::api::AppState;
use crate::config::Config;
use crate::db::Db;

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Database(#[from] db::OpenError),
    #[error("could not listen on {0}: {1}")]
    Bind(SocketAddr, std::io::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// A server that is accepting connections.
pub struct Running {
    /// Where the sync API listens. Differs from the configuration when that
    /// asked for port 0.
    pub addr: SocketAddr,
    pub state: AppState,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Running {
    /// Waits until the server has stopped.
    pub async fn wait(self) -> std::io::Result<()> {
        self.task.await.unwrap_or_else(|e| Err(std::io::Error::other(e)))
    }
}

/// Opens the database and starts serving. Stops when `shutdown` completes.
pub async fn start(config: Config, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<Running, StartError> {
    std::fs::create_dir_all(&config.data_dir)?;
    let db = Db::open(&config.db_path())?;
    let listener = TcpListener::bind(config.listen)
        .await
        .map_err(|e| StartError::Bind(config.listen, e))?;
    let addr = listener.local_addr()?;
    let state = AppState::new(config, db);
    let app = api::router(state.clone());
    let pruning = tokio::spawn(prune::run_forever(state.clone()));
    let task = tokio::spawn(async move {
        let result = axum::serve(listener, app).with_graceful_shutdown(shutdown).await;
        pruning.abort();
        result
    });
    Ok(Running { addr, state, task })
}
