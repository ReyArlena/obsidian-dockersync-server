//! Accepts connections, with the limits a port that strangers can reach needs.
//!
//! A client that opens connections and then says nothing, or says it very
//! slowly, costs it almost nothing. Without a limit each one stays open for
//! good. Here a connection has to send the head of its request in time, a
//! connection that is kept open may not sit idle for longer than that, and
//! only so many are open at once.

use std::future::Future;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};

use crate::config::Limits;

/// How long requests that are being answered get to finish when the server stops.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Pause after the system refuses a new connection, for example because too
/// many files are open.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

/// Errors of `accept` that are about the one connection, not about the listener.
fn about_the_connection(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused | io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
    )
}

/// Serves `app` on `listener` until `shutdown` completes.
///
/// HTTP/1.1 only. HTTPS comes from the proxy in front, and proxies speak
/// HTTP/1.1 to a plain HTTP server. An HTTP/2 connection can stay open and
/// silent for as long as the client likes, which the limit on connections is
/// there to prevent.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    limits: &Limits,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    let mut http = http1::Builder::new();
    // The timer of the head runs whenever the server waits for a request, so
    // it also closes a connection that is kept open and not used.
    http.timer(TokioTimer::new()).header_read_timeout(limits.head_timeout);
    let slots = Arc::new(Semaphore::new(limits.max_connections));
    let (stop, stopping) = watch::channel(());
    let mut shutdown = pin!(shutdown);

    loop {
        // No free slot, no accept: further connections wait in the queue of
        // the system and are served when one frees up.
        let slot = tokio::select! {
            slot = slots.clone().acquire_owned() => slot.expect("the semaphore is never closed"),
            () = &mut shutdown => break,
        };
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    if !about_the_connection(&error) {
                        tracing::warn!("could not accept a connection: {error}");
                        tokio::time::sleep(ACCEPT_PAUSE).await;
                    }
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let _ = stream.set_nodelay(true);
        let service = TowerToHyperService::new(app.clone());
        let connection = http.serve_connection(TokioIo::new(stream), service).with_upgrades();
        let mut stopping = stopping.clone();
        tokio::spawn(async move {
            let mut connection = pin!(connection);
            let result = tokio::select! {
                result = connection.as_mut() => result,
                // The server stops: finish the request that is being answered, take no more.
                _ = stopping.changed() => {
                    connection.as_mut().graceful_shutdown();
                    connection.await
                }
            };
            if let Err(error) = result {
                tracing::debug!("connection closed: {error}");
            }
            drop(slot);
        });
    }

    drop(listener);
    drop(stop);
    // Every connection holds a slot, so all slots free means all are closed.
    let all = u32::try_from(limits.max_connections).unwrap_or(u32::MAX);
    if tokio::time::timeout(SHUTDOWN_GRACE, slots.acquire_many(all))
        .await
        .is_err()
    {
        tracing::debug!("stopped with requests still being answered");
    }
    Ok(())
}
