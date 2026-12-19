mod common;

use common::{TestServer, id};
use dockersync::admin;
use reqwest::StatusCode;
use serde_json::{Value, json};

#[tokio::test]
async fn info_needs_no_sign_in() {
    let server = TestServer::start().await;
    let body: Value = server
        .http
        .get(server.url("/info"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["name"], "dockersync");
    assert_eq!(body["protocol"], json!({ "min": 1, "max": 1 }));
}

#[tokio::test]
async fn everything_else_needs_a_token() {
    let server = TestServer::start().await;
    for path in ["/me", "/vaults", "/devices", &format!("/vaults/{}/changes", id('a'))] {
        let response = server.http.get(server.url(path)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
        let response = server
            .http
            .get(server.url(path))
            .bearer_auth("dsd_wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn sign_in_needs_the_account_key() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");

    let wrong = server
        .http
        .post(server.url("/devices"))
        .json(&json!({ "user": "rey", "account_key": "dsk_guess", "device_name": "phone" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
    let body: Value = wrong.json().await.unwrap();
    assert_eq!(body["error"]["code"], "bad_credentials");

    // The user name is not case sensitive, and spaces around the key are ignored.
    let device = server.sign_in("Rey", &format!(" {key}\n"), "phone").await;
    let me = device.get_json("/me").await;
    assert_eq!(me["user"], "rey");
    assert_eq!(me["device_id"], device.id);
}

/// One try to sign in.
async fn try_sign_in(server: &TestServer, body: Value) -> reqwest::Response {
    server
        .http
        .post(server.url("/devices"))
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn try_key(server: &TestServer, user: &str, key: &str) -> reqwest::Response {
    try_sign_in(
        server,
        json!({ "user": user, "account_key": key, "device_name": "phone" }),
    )
    .await
}

#[tokio::test]
async fn repeated_wrong_keys_lock_sign_in_for_that_name() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    for _ in 0..3 {
        assert_eq!(
            try_key(&server, "rey", "dsk_guess").await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    // Now even the right key is refused for a while, and the answer says how long.
    let locked = try_key(&server, "rey", &key).await;
    assert_eq!(locked.status(), StatusCode::TOO_MANY_REQUESTS);
    let wait: u64 = locked.headers()["retry-after"].to_str().unwrap().parse().unwrap();
    assert!((1..=60).contains(&wait), "{wait}");
    let body: Value = locked.json().await.unwrap();
    assert_eq!(body["error"]["code"], "rate_limited");
    assert_eq!(body["error"]["retry_after"], wait);
    assert_eq!(
        body["error"]["message"],
        "too many wrong account keys, try again in 1 minute"
    );
}

#[tokio::test]
async fn two_wrong_keys_do_not_lock_and_the_right_one_starts_over() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    for _ in 0..3 {
        for _ in 0..2 {
            assert_eq!(
                try_key(&server, "rey", "dsk_guess").await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(try_key(&server, "rey", &key).await.status(), StatusCode::OK);
        // Signed out again, so that the name of the device is free for the next round.
        admin::revoke_devices(&server.running.state.db, "rey", None).unwrap();
    }
}

#[tokio::test]
async fn wrong_keys_for_other_names_lock_nobody_else() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    // Far more than it takes to lock one name, and some names that cannot exist.
    for index in 0..40 {
        for name in [format!("guess{index}"), format!("Not A Name {index}")] {
            let status = try_key(&server, &name, "dsk_guess").await.status();
            assert!(
                status == StatusCode::UNAUTHORIZED || status == StatusCode::TOO_MANY_REQUESTS,
                "{status}"
            );
        }
    }
    assert_eq!(try_key(&server, "rey", &key).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_name_that_does_not_exist_locks_like_one_that_does() {
    let server = TestServer::start().await;
    for _ in 0..3 {
        assert_eq!(
            try_key(&server, "nobody", "dsk_guess").await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        try_key(&server, "nobody", "dsk_guess").await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn wrong_keys_sent_at_the_same_time_do_not_all_get_through() {
    let server = TestServer::start().await;
    server.add_user("rey");
    let tries = (0..20).map(|_| try_key(&server, "rey", "dsk_guess"));
    let answers = futures_util::future::join_all(tries).await;
    let checked = answers
        .iter()
        .filter(|answer| answer.status() == StatusCode::UNAUTHORIZED)
        .count();
    assert_eq!(checked, 3);
}

#[tokio::test]
async fn a_device_name_that_is_in_use_is_pointed_out() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    let first = server.sign_in("rey", &key, "Laptop").await;
    let sign_in = |name: &'static str, allow: bool| {
        let mut body = json!({ "user": "rey", "account_key": key, "device_name": name });
        if allow {
            body["allow_same_name"] = json!(true);
        }
        try_sign_in(&server, body)
    };

    // Upper and lower case are the same name.
    for name in ["Laptop", "laptop", " LAPTOP "] {
        let taken = sign_in(name, false).await;
        assert_eq!(taken.status(), StatusCode::CONFLICT, "{name}");
        let body: Value = taken.json().await.unwrap();
        assert_eq!(body["error"]["code"], "device_name_taken");
    }
    // Being told so is not a wrong key: it never locks the name.
    for _ in 0..5 {
        assert_eq!(sign_in("Laptop", false).await.status(), StatusCode::CONFLICT);
    }
    let devices = first.get_json("/devices").await;
    assert_eq!(devices["devices"].as_array().unwrap().len(), 1);

    // Another name is fine, and so is the same one if the device asks for it.
    assert_eq!(sign_in("Phone", false).await.status(), StatusCode::OK);
    assert_eq!(sign_in("Laptop", true).await.status(), StatusCode::OK);

    // The name of a device that was signed out is free again.
    let old: Value = sign_in("Tablet", false).await.json().await.unwrap();
    assert_eq!(sign_in("Tablet", false).await.status(), StatusCode::CONFLICT);
    let signed_out = first
        .request(reqwest::Method::DELETE, &format!("/devices/{}", old["device_id"]))
        .send()
        .await
        .unwrap();
    assert_eq!(signed_out.status(), StatusCode::OK);
    assert_eq!(sign_in("Tablet", false).await.status(), StatusCode::OK);

    // Somebody else's devices are not in the way, and a wrong key learns nothing.
    let other = server.add_user("sam");
    server.sign_in("sam", &other, "Laptop").await;
    let wrong = try_sign_in(
        &server,
        json!({ "user": "rey", "account_key": "dsk_guess", "device_name": "Laptop" }),
    )
    .await;
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_new_account_key_keeps_devices_signed_in() {
    let server = TestServer::start().await;
    let old_key = server.add_user("rey");
    let device = server.sign_in("rey", &old_key, "laptop").await;

    let new_key = admin::reset_key(&server.running.state.db, "rey").unwrap();
    assert_eq!(device.get("/me").await.status(), StatusCode::OK);

    let with_old = server
        .http
        .post(server.url("/devices"))
        .json(&json!({ "user": "rey", "account_key": old_key, "device_name": "phone" }))
        .send()
        .await
        .unwrap();
    assert_eq!(with_old.status(), StatusCode::UNAUTHORIZED);
    server.sign_in("rey", &new_key, "phone").await;
}

#[tokio::test]
async fn a_revoked_device_is_signed_out() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    let laptop = server.sign_in("rey", &key, "laptop").await;
    let phone = server.sign_in("rey", &key, "phone").await;

    let listed = laptop.get_json("/devices").await;
    assert_eq!(listed["devices"].as_array().unwrap().len(), 2);
    assert_eq!(listed["current"], laptop.id);

    let response = laptop
        .request(reqwest::Method::DELETE, &format!("/devices/{}", phone.id))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(phone.get("/me").await.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(laptop.get("/me").await.status(), StatusCode::OK);

    // The device stays on the list, marked as signed out, so history can still name it.
    let listed = laptop.get_json("/devices").await;
    let revoked: Vec<bool> = listed["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|device| device["revoked"].as_bool().unwrap())
        .collect();
    assert_eq!(revoked, [false, true]);

    // From the command line: all devices of the user.
    assert_eq!(admin::revoke_devices(&server.running.state.db, "rey", None).unwrap(), 1);
    assert_eq!(laptop.get("/me").await.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn users_cannot_reach_each_others_vaults_or_devices() {
    let server = TestServer::start().await;
    let rey = server.user_with_device("rey").await;
    let sam = server.user_with_device("sam").await;
    let vault = id('a');
    rey.create_vault(&vault).await;
    let blob = rey.upload(&vault, b"secret").await;

    assert_eq!(sam.get_json("/vaults").await["vaults"], json!([]));
    for path in [
        format!("/vaults/{vault}"),
        format!("/vaults/{vault}/key"),
        format!("/vaults/{vault}/changes"),
        format!("/vaults/{vault}/deleted"),
        format!("/vaults/{vault}/blobs/{blob}"),
    ] {
        assert_eq!(sam.get(&path).await.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let push = sam
        .post(&format!("/vaults/{vault}/batch"), json!({ "changes": [] }))
        .await;
    assert_eq!(push.status(), StatusCode::NOT_FOUND);
    let upload = sam
        .request(reqwest::Method::POST, &format!("/vaults/{vault}/blobs"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::NOT_FOUND);
    // The same vault id cannot be taken by someone else either.
    let taken = sam
        .post("/vaults", json!({ "id": vault, "label": "Mine", "envelope": {} }))
        .await;
    assert_eq!(taken.status(), StatusCode::CONFLICT);

    let revoke = sam
        .request(reqwest::Method::DELETE, &format!("/devices/{}", rey.id))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::NOT_FOUND);
    assert_eq!(rey.get("/me").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn removing_a_user_removes_their_files() {
    let server = TestServer::start().await;
    let rey = server.user_with_device("rey").await;
    let vault = id('a');
    rey.create_vault(&vault).await;
    let blob = rey.upload(&vault, b"content").await;
    let on_disk = server.running.state.blobs.path(&vault, &blob);
    assert!(on_disk.exists());

    let state = &server.running.state;
    assert_eq!(
        admin::remove_user(&state.db, &state.blobs, &state.shares, "rey").unwrap(),
        1
    );
    assert!(!on_disk.exists());
    assert_eq!(rey.get("/me").await.status(), StatusCode::UNAUTHORIZED);
    assert!(admin::list_users(&state.db).unwrap().is_empty());
}
