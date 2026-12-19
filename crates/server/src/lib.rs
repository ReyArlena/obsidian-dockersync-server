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
pub mod serve;
pub mod share;
pub mod store;
pub mod util;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;

use crate::api::AppState;
use crate::config::{Config, Limits};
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
    /// Where the share pages are served, if sharing is on.
    pub share_addr: Option<SocketAddr>,
    pub state: AppState,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Running {
    /// Waits until the server has stopped.
    pub async fn wait(self) -> std::io::Result<()> {
        self.task.await.unwrap_or_else(|e| Err(std::io::Error::other(e)))
    }
}

async fn bind(addr: SocketAddr) -> Result<TcpListener, StartError> {
    TcpListener::bind(addr).await.map_err(|e| StartError::Bind(addr, e))
}

/// Opens the database and starts serving. Stops when `shutdown` completes.
pub async fn start(config: Config, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<Running, StartError> {
    std::fs::create_dir_all(&config.data_dir)?;
    let db = Db::open(&config.db_path())?;
    let listener = bind(config.listen).await?;
    let addr = listener.local_addr()?;
    // The share pages get their own port, so that no address or header can
    // lead a visitor of a public page to the sync API.
    let share_listener = match config.share_url {
        Some(_) => {
            std::fs::create_dir_all(share::shares_dir(&config.data_dir))?;
            Some(bind(config.share_listen).await?)
        }
        None => None,
    };
    let share_addr = share_listener.as_ref().map(TcpListener::local_addr).transpose()?;
    let share_site = share::site::router(share::shares_dir(&config.data_dir));

    let limits = config.limits.clone();
    let state = AppState::new(config, db);
    let app = api::router(state.clone());
    let pruning = tokio::spawn(prune::run_forever(state.clone()));
    let stop = Arc::new(tokio::sync::Notify::new());
    let task = tokio::spawn({
        let stop = stop.clone();
        async move {
            let sharing = share_listener.map(|listener| {
                let stop = stop.clone();
                let limits = limits.clone();
                tokio::spawn(async move {
                    serve::serve(listener, share_site, &limits, async move { stop.notified().await }).await
                })
            });
            let result = serve::serve(listener, app, &limits, shutdown).await;
            pruning.abort();
            stop.notify_one();
            if let Some(sharing) = sharing {
                let _ = sharing.await;
            }
            result
        }
    });
    Ok(Running {
        addr,
        share_addr,
        state,
        task,
    })
}

/// Serves only the share pages, from the shares folder under `data_dir`.
/// Opens nothing else: no database, no encrypted files. For a container
/// that has only that folder, read-only.
pub async fn start_share_site(
    data_dir: &std::path::Path,
    listen: SocketAddr,
    limits: Limits,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(SocketAddr, tokio::task::JoinHandle<std::io::Result<()>>), StartError> {
    let listener = bind(listen).await?;
    let addr = listener.local_addr()?;
    let site = share::site::router(share::shares_dir(data_dir));
    let task = tokio::spawn(async move { serve::serve(listener, site, &limits, shutdown).await });
    Ok((addr, task))
}
