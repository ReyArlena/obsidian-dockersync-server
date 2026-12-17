mod common;

use std::time::Duration;

use common::{TestServer, id, tag};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn open(server: &TestServer, vault: &str, token: &str) -> Socket {
    let (mut socket, _) = connect_async(server.ws_url(vault)).await.unwrap();
    socket
        .send(Message::Text(
            json!({ "type": "auth", "token": token }).to_string().into(),
        ))
        .await
        .unwrap();
    socket
}

/// The next JSON message, skipping pings.
async fn next(socket: &mut Socket) -> Option<Value> {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("a message in time")?;
        match message {
            Ok(Message::Text(text)) => return Some(serde_json::from_str(&text).unwrap()),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
}

#[tokio::test]
async fn devices_hear_about_changes_from_other_devices() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    let laptop = server.sign_in("rey", &key, "laptop").await;
    let phone = server.sign_in("rey", &key, "phone").await;
    let vault = id('a');
    laptop.create_vault(&vault).await;
    laptop.write(&vault, &id('1'), 0, &tag('a'), b"one").await;

    let mut socket = open(&server, &vault, &phone.token).await;
    assert_eq!(next(&mut socket).await.unwrap(), json!({ "type": "ready", "seq": 1 }));

    laptop.write(&vault, &id('1'), 1, &tag('a'), b"two").await;
    assert_eq!(next(&mut socket).await.unwrap(), json!({ "type": "change", "seq": 2 }));

    // A push in which nothing was accepted is not announced.
    laptop.write(&vault, &id('1'), 1, &tag('a'), b"stale").await;
    laptop.write(&vault, &id('2'), 0, &tag('b'), b"new").await;
    assert_eq!(next(&mut socket).await.unwrap(), json!({ "type": "change", "seq": 3 }));

    socket
        .send(Message::Text(json!({ "type": "ping" }).to_string().into()))
        .await
        .unwrap();
    assert_eq!(next(&mut socket).await.unwrap(), json!({ "type": "pong" }));
}

#[tokio::test]
async fn live_connection_needs_a_token_and_the_owners_vault() {
    let server = TestServer::start().await;
    let rey = server.user_with_device("rey").await;
    let sam = server.user_with_device("sam").await;
    let vault = id('a');
    rey.create_vault(&vault).await;

    let mut wrong = open(&server, &vault, "dsd_wrong").await;
    assert_eq!(next(&mut wrong).await.unwrap()["code"], "unauthorized");
    assert!(next(&mut wrong).await.is_none());

    let mut other = open(&server, &vault, &sam.token).await;
    assert_eq!(next(&mut other).await.unwrap()["code"], "not_found");
    assert!(next(&mut other).await.is_none());

    // Anything but an auth message first closes the connection.
    let (mut socket, _) = connect_async(server.ws_url(&vault)).await.unwrap();
    socket
        .send(Message::Text(json!({ "type": "ping" }).to_string().into()))
        .await
        .unwrap();
    assert!(next(&mut socket).await.is_none());
}
