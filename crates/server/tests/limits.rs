//! What keeps slow or greedy clients from tying the server up.

mod common;

use std::time::{Duration, Instant};

use common::{TestServer, config, id};
use dockersync::config::Limits;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Error as SocketError;

const SHORT: Duration = Duration::from_millis(400);
/// Long enough that only a limit can be what ended something.
const PATIENCE: Duration = Duration::from_secs(5);

async fn server_with(limits: Limits) -> TestServer {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir);
    config.limits = limits;
    TestServer::start_with(config, dir).await
}

/// Reads until the server closes the connection. Panics if it never does.
async fn read_to_close(stream: &mut TcpStream) -> String {
    let mut answer = Vec::new();
    tokio::time::timeout(PATIENCE, stream.read_to_end(&mut answer))
        .await
        .expect("the server closes the connection")
        .ok();
    String::from_utf8_lossy(&answer).into_owned()
}

#[tokio::test]
async fn a_connection_that_says_nothing_is_closed() {
    let limits = Limits {
        head_timeout: SHORT,
        ..Limits::default()
    };
    let server = server_with(limits).await;
    for addr in [server.addr, server.running.share_addr.unwrap()] {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let started = Instant::now();
        assert_eq!(read_to_close(&mut stream).await, "");
        assert!(started.elapsed() >= SHORT, "{addr}");
    }
}

#[tokio::test]
async fn a_request_head_that_dribbles_in_is_cut_off() {
    let limits = Limits {
        head_timeout: SHORT,
        ..Limits::default()
    };
    let server = server_with(limits).await;
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    let started = Instant::now();
    // A whole request, a byte every now and then. Without a limit it would be
    // answered in the end, having kept the connection for as long as it liked.
    for byte in b"GET /api/v1/info HTTP/1.1\r\nHost: x\r\n\r\n" {
        if stream.write_all(&[*byte]).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let answer = read_to_close(&mut stream).await;
    assert!(!answer.contains("200 OK"), "{answer}");
    assert!(started.elapsed() < PATIENCE);
}

#[tokio::test]
async fn a_connection_that_is_kept_open_and_not_used_is_closed() {
    let limits = Limits {
        head_timeout: SHORT,
        ..Limits::default()
    };
    let server = server_with(limits).await;
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    stream
        .write_all(b"GET /api/v1/info HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let answer = read_to_close(&mut stream).await;
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
}

#[tokio::test]
async fn a_request_body_that_dribbles_in_is_answered_with_a_timeout() {
    let limits = Limits {
        request_timeout: SHORT,
        ..Limits::default()
    };
    let server = server_with(limits).await;
    let mut stream = TcpStream::connect(server.addr).await.unwrap();
    // A sign-in whose body never arrives in full. No token is needed to try this.
    stream
        .write_all(b"POST /api/v1/devices HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: 4096\r\n\r\n{\"user\":")
        .await
        .unwrap();
    let mut answer = vec![0u8; 256];
    let read = tokio::time::timeout(PATIENCE, stream.read(&mut answer))
        .await
        .expect("an answer in time")
        .unwrap();
    let answer = String::from_utf8_lossy(&answer[..read]).into_owned();
    assert!(answer.starts_with("HTTP/1.1 408"), "{answer}");
}

#[tokio::test]
async fn an_upload_that_stalls_is_given_up_but_a_slow_one_is_not() {
    let limits = Limits {
        request_timeout: Duration::from_millis(100),
        upload_idle_timeout: SHORT,
        ..Limits::default()
    };
    let server = server_with(limits).await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let head = format!(
        "POST /api/v1/vaults/{vault}/blobs HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {}\r\nContent-Length: 40\r\n\r\n",
        device.token
    );

    // Slow: longer than a request may take, but bytes keep coming.
    let mut slow = TcpStream::connect(server.addr).await.unwrap();
    slow.write_all(head.as_bytes()).await.unwrap();
    for _ in 0..4 {
        slow.write_all(b"0123456789").await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let mut answer = vec![0u8; 256];
    let read = slow.read(&mut answer).await.unwrap();
    let answer = String::from_utf8_lossy(&answer[..read]).into_owned();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");

    // Stalled: the rest never comes.
    let mut stalled = TcpStream::connect(server.addr).await.unwrap();
    stalled.write_all(head.as_bytes()).await.unwrap();
    stalled.write_all(b"0123456789").await.unwrap();
    let mut answer = vec![0u8; 512];
    let read = tokio::time::timeout(PATIENCE, stalled.read(&mut answer))
        .await
        .expect("an answer in time")
        .unwrap();
    let answer = String::from_utf8_lossy(&answer[..read]).into_owned();
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
}

#[tokio::test]
async fn only_so_many_connections_are_open_at_once() {
    let limits = Limits {
        max_connections: 2,
        head_timeout: Duration::from_secs(2),
        ..Limits::default()
    };
    let server = server_with(limits).await;
    // Two connections that say nothing take both slots.
    let _silent = [
        TcpStream::connect(server.addr).await.unwrap(),
        TcpStream::connect(server.addr).await.unwrap(),
    ];
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    let early = tokio::time::timeout(Duration::from_millis(500), server.http.get(server.url("/info")).send()).await;
    assert!(early.is_err(), "answered while every slot was taken");

    // It waits its turn, and gets it when the silent ones are closed.
    let answer = tokio::time::timeout(PATIENCE, server.http.get(server.url("/info")).send())
        .await
        .expect("an answer once a slot is free")
        .unwrap();
    assert_eq!(answer.status(), StatusCode::OK);
    assert!(started.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn only_so_many_live_connections_wait_to_sign_in() {
    let limits = Limits {
        max_live_waiting: 2,
        live_auth_timeout: SHORT,
        ..Limits::default()
    };
    let server = server_with(limits).await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;

    let (first, _) = connect_async(server.ws_url(&vault)).await.unwrap();
    let (second, _) = connect_async(server.ws_url(&vault)).await.unwrap();
    match connect_async(server.ws_url(&vault)).await {
        Err(SocketError::Http(answer)) => {
            assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body: Value = serde_json::from_slice(answer.body().as_deref().unwrap()).unwrap();
            assert_eq!(body["error"]["code"], "busy");
        }
        other => panic!("expected to be turned away, got {other:?}"),
    }

    // A connection that signs in stops counting.
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let mut first = first;
    first
        .send(Message::Text(
            json!({ "type": "auth", "token": device.token }).to_string().into(),
        ))
        .await
        .unwrap();
    let ready = first.next().await.unwrap().unwrap();
    assert!(ready.to_text().unwrap().contains("ready"));
    let (third, _) = connect_async(server.ws_url(&vault)).await.unwrap();

    // And so does one that took too long.
    tokio::time::sleep(SHORT * 2).await;
    let (_fourth, _) = connect_async(server.ws_url(&vault)).await.unwrap();
    let (_fifth, _) = connect_async(server.ws_url(&vault)).await.unwrap();
    drop((second, third));
}
