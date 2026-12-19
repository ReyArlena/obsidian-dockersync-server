//! A real server on a free port with its data in a temporary folder.
#![allow(dead_code)]

use std::net::SocketAddr;

use dockersync::admin;
use dockersync::config::{Config, Limits};
use dockersync::{Running, start};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::oneshot;

pub struct TestServer {
    pub addr: SocketAddr,
    pub running: Running,
    pub dir: TempDir,
    pub http: Client,
    _stop: oneshot::Sender<()>,
}

pub fn config(dir: &TempDir) -> Config {
    Config {
        data_dir: dir.path().to_path_buf(),
        listen: "127.0.0.1:0".parse().unwrap(),
        max_file_bytes: 1024 * 1024,
        history_days: 30,
        history_days_max: 365,
        share_listen: "127.0.0.1:0".parse().unwrap(),
        share_url: Some("https://share.test".into()),
        limits: Limits::default(),
    }
}

impl TestServer {
    pub async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        Self::start_with(config(&dir), dir).await
    }

    pub async fn start_with(config: Config, dir: TempDir) -> Self {
        let (stop, stopped) = oneshot::channel::<()>();
        let running = start(config, async {
            let _ = stopped.await;
        })
        .await
        .unwrap();
        Self {
            addr: running.addr,
            running,
            dir,
            http: Client::new(),
            _stop: stop,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}/api/v1{path}", self.addr)
    }

    /// Address of a page on the share site.
    pub fn share_url(&self, path: &str) -> String {
        format!("http://{}{path}", self.running.share_addr.expect("sharing is on"))
    }

    pub fn ws_url(&self, vault: &str) -> String {
        format!("ws://{}/api/v1/vaults/{vault}/live", self.addr)
    }

    /// Creates a user and returns the account key.
    pub fn add_user(&self, name: &str) -> String {
        admin::add_user(&self.running.state.db, name, None).unwrap()
    }

    /// Creates a user and signs one device in.
    pub async fn user_with_device(&self, name: &str) -> Device<'_> {
        let key = self.add_user(name);
        self.sign_in(name, &key, "test device").await
    }

    pub async fn sign_in(&self, user: &str, key: &str, device_name: &str) -> Device<'_> {
        let response = self
            .http
            .post(self.url("/devices"))
            .json(&json!({ "user": user, "account_key": key, "device_name": device_name }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "sign in");
        let body: Value = response.json().await.unwrap();
        Device {
            server: self,
            id: body["device_id"].as_i64().unwrap(),
            token: body["token"].as_str().unwrap().to_owned(),
        }
    }
}

pub struct Device<'a> {
    pub server: &'a TestServer,
    pub id: i64,
    pub token: String,
}

impl Device<'_> {
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.server
            .http
            .request(method, self.server.url(path))
            .bearer_auth(&self.token)
    }

    pub async fn get(&self, path: &str) -> Response {
        self.request(Method::GET, path).send().await.unwrap()
    }

    pub async fn get_json(&self, path: &str) -> Value {
        let response = self.get(path).await;
        assert_eq!(response.status(), StatusCode::OK, "GET {path}");
        response.json().await.unwrap()
    }

    pub async fn post(&self, path: &str, body: Value) -> Response {
        self.request(Method::POST, path).json(&body).send().await.unwrap()
    }

    pub async fn create_vault(&self, id: &str) -> Value {
        let response = self
            .post("/vaults", json!({ "id": id, "label": "Notes", "envelope": { "v": 1 } }))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "create vault");
        response.json().await.unwrap()
    }

    /// Uploads bytes and returns their hash.
    pub async fn upload(&self, vault: &str, bytes: &[u8]) -> String {
        let response = self
            .request(Method::POST, &format!("/vaults/{vault}/blobs"))
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "upload");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["hash"], sha256(bytes));
        body["hash"].as_str().unwrap().to_owned()
    }

    /// Pushes one change and returns its outcome.
    pub async fn push(&self, vault: &str, change: Value) -> Value {
        let response = self
            .post(&format!("/vaults/{vault}/batch"), json!({ "changes": [change] }))
            .await;
        assert_eq!(response.status(), StatusCode::OK, "batch");
        let body: Value = response.json().await.unwrap();
        body["results"][0].clone()
    }

    /// Uploads content and pushes it as a version of a file.
    pub async fn write(&self, vault: &str, file: &str, base_version: i64, path_tag: &str, content: &[u8]) -> Value {
        let blob = self.upload(vault, content).await;
        self.push(vault, change(file, base_version, path_tag, &blob, content.len()))
            .await
    }
}

pub fn change(file: &str, base_version: i64, path_tag: &str, blob: &str, size: usize) -> Value {
    json!({ "id": file, "base_version": base_version, "path_tag": path_tag, "meta": "bWV0YQ==", "blob": blob, "size": size })
}

pub fn deletion(file: &str, base_version: i64, path_tag: &str) -> Value {
    json!({ "id": file, "base_version": base_version, "deleted": true, "path_tag": path_tag, "meta": "bWV0YQ==" })
}

pub fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A 32 character id made of one repeated hex digit.
pub fn id(digit: char) -> String {
    std::iter::repeat_n(digit, 32).collect()
}

/// A 64 character path tag made of one repeated hex digit.
pub fn tag(digit: char) -> String {
    std::iter::repeat_n(digit, 64).collect()
}
