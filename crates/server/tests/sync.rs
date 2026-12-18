mod common;

use common::{TestServer, change, config, deletion, id, sha256, tag};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[tokio::test]
async fn vault_keeps_its_envelope_and_settings() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    let created = device.create_vault(&vault).await;
    assert_eq!(created["history_days"], 30);
    assert_eq!(created["seq"], 0);

    assert_eq!(
        device.get_json(&format!("/vaults/{vault}/key")).await["envelope"],
        json!({ "v": 1 })
    );

    let patch = |body: Value| {
        device
            .request(Method::PATCH, &format!("/vaults/{vault}"))
            .json(&body)
            .send()
    };
    let updated: Value = patch(json!({ "history_days": 90, "label": "Work" }))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["history_days"], 90);
    assert_eq!(updated["label"], "Work");
    assert_eq!(
        patch(json!({ "history_days": 366 })).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );

    let replaced = device
        .request(Method::PUT, &format!("/vaults/{vault}/key"))
        .json(&json!({ "envelope": { "v": 1, "new": true } }))
        .send()
        .await
        .unwrap();
    assert_eq!(replaced.status(), StatusCode::OK);
    assert_eq!(
        device.get_json(&format!("/vaults/{vault}/key")).await["envelope"]["new"],
        true
    );
}

#[tokio::test]
async fn blobs_are_stored_by_hash_and_limited_in_size() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;

    let hash = device.upload(&vault, b"ciphertext").await;
    let back = device.get(&format!("/vaults/{vault}/blobs/{hash}")).await;
    assert_eq!(back.status(), StatusCode::OK);
    assert_eq!(back.bytes().await.unwrap().as_ref(), b"ciphertext");

    let unknown = device
        .get(&format!("/vaults/{vault}/blobs/{}", sha256(b"never uploaded")))
        .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let mismatch = device
        .request(Method::POST, &format!("/vaults/{vault}/blobs"))
        .header("x-blob-hash", sha256(b"something else"))
        .body("ciphertext 2")
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        device
            .get(&format!("/vaults/{vault}/blobs/{}", sha256(b"ciphertext 2")))
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // The test server allows 1 MiB.
    let too_large = device
        .request(Method::POST, &format!("/vaults/{vault}/blobs"))
        .body(vec![0u8; 1024 * 1024 + 1])
        .send()
        .await
        .unwrap();
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn storage_limit_of_the_user_is_enforced() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    dockersync::admin::set_quota(&server.running.state.db, "rey", Some(100)).unwrap();
    let vault = id('a');
    device.create_vault(&vault).await;
    device.upload(&vault, &[1u8; 60]).await;
    let over = device
        .request(Method::POST, &format!("/vaults/{vault}/blobs"))
        .body(vec![2u8; 60])
        .send()
        .await
        .unwrap();
    assert_eq!(over.status(), StatusCode::INSUFFICIENT_STORAGE);
    let body: Value = over.json().await.unwrap();
    assert_eq!(body["error"]["code"], "quota_exceeded");
    device.upload(&vault, &[3u8; 40]).await;
}

#[tokio::test]
async fn push_is_accepted_only_on_the_version_the_client_saw() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    let laptop = server.sign_in("rey", &key, "laptop").await;
    let phone = server.sign_in("rey", &key, "phone").await;
    let vault = id('a');
    laptop.create_vault(&vault).await;
    let file = id('1');

    let created = laptop.write(&vault, &file, 0, &tag('a'), b"one").await;
    assert_eq!(created, json!({ "status": "ok", "id": file, "version": 1, "seq": 1 }));

    // Both devices saw version 1. The laptop pushes first.
    let second = laptop.write(&vault, &file, 1, &tag('a'), b"two").await;
    assert_eq!(second["version"], 2);
    let late = phone.write(&vault, &file, 1, &tag('a'), b"three").await;
    assert_eq!(late["status"], "conflict");
    assert_eq!(late["current"]["version"], 2);
    assert_eq!(late["current"]["blob"], sha256(b"two"));
    assert_eq!(late["current"]["device"], laptop.id);

    // After taking the current version as its base the phone may push.
    let merged = phone.write(&vault, &file, 2, &tag('a'), b"two and three").await;
    assert_eq!(merged, json!({ "status": "ok", "id": file, "version": 3, "seq": 3 }));

    // A new file must start from 0, and a file the server has never seen cannot have a base.
    assert_eq!(
        laptop.write(&vault, &file, 0, &tag('a'), b"again").await["status"],
        "conflict"
    );
    let unknown = laptop.write(&vault, &id('9'), 4, &tag('9'), b"x").await;
    assert_eq!(unknown, json!({ "status": "conflict", "id": id('9'), "current": null }));
}

#[tokio::test]
async fn two_live_files_cannot_share_a_path() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;

    assert_eq!(
        device.write(&vault, &id('1'), 0, &tag('a'), b"first").await["status"],
        "ok"
    );
    let second = device.write(&vault, &id('2'), 0, &tag('a'), b"second").await;
    assert_eq!(second["status"], "path_taken");
    assert_eq!(second["other"]["id"], id('1'));

    // Renaming onto a taken path is refused too.
    assert_eq!(
        device.write(&vault, &id('2'), 0, &tag('b'), b"second").await["status"],
        "ok"
    );
    assert_eq!(
        device.write(&vault, &id('2'), 1, &tag('a'), b"second").await["status"],
        "path_taken"
    );

    // Once the first file is deleted its path is free.
    assert_eq!(
        device.push(&vault, deletion(&id('1'), 1, &tag('a'))).await["status"],
        "ok"
    );
    assert_eq!(
        device.write(&vault, &id('2'), 1, &tag('a'), b"second").await["status"],
        "ok"
    );
    // And the deleted file cannot come back onto it.
    assert_eq!(
        device.write(&vault, &id('1'), 2, &tag('a'), b"first").await["status"],
        "path_taken"
    );
}

#[tokio::test]
async fn files_can_trade_paths_in_one_batch() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let blob = device.upload(&vault, b"text").await;
    let (sender, vault_id) = (&device, &vault);
    let batch = |changes: Vec<Value>| async move {
        let response = sender
            .post(&format!("/vaults/{vault_id}/batch"), json!({ "changes": changes }))
            .await;
        let body: Value = response.json().await.unwrap();
        assert!(body["results"].is_array(), "{body}");
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|result| result["status"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let at = |file: char, base: i64, path: char| change(&id(file), base, &tag(path), &blob, 4);
    assert_eq!(
        batch(vec![at('1', 0, 'a'), at('2', 0, 'b'), at('3', 0, 'c'), at('4', 0, 'd')]).await,
        ["ok", "ok", "ok", "ok"]
    );

    // Two notes swap names: neither could go first.
    assert_eq!(batch(vec![at('1', 1, 'b'), at('2', 1, 'a')]).await, ["ok", "ok"]);
    // Three go round. A fourth that wants one of those paths too does not get it.
    assert_eq!(
        batch(vec![at('1', 2, 'a'), at('2', 2, 'c'), at('3', 1, 'b'), at('4', 1, 'b')]).await,
        ["ok", "ok", "ok", "path_taken"]
    );
    // A path that comes free further down the list is no obstacle either.
    assert_eq!(batch(vec![at('4', 1, 'e'), at('1', 3, 'd')]).await, ["ok", "ok"]);
    assert_eq!(batch(vec![at('2', 3, 'a'), at('1', 4, 'f')]).await, ["ok", "ok"]);

    // Where the files are now: 1 at f, 2 at a, 3 at b, 4 at e.
    // A trade is not a way for two files to end up at one path: the first that asked gets it.
    assert_eq!(
        batch(vec![at('3', 2, 'a'), at('4', 2, 'a'), at('2', 4, 'b')]).await,
        ["ok", "path_taken", "ok"]
    );
    // Nor is half a trade accepted when the other half is out of date.
    assert_eq!(
        batch(vec![at('3', 3, 'b'), at('2', 4, 'a')]).await,
        ["path_taken", "conflict"]
    );
    // Nothing of the refused batches was kept.
    let listed = device.get_json(&format!("/vaults/{vault}/changes?since=0")).await;
    let mut versions: Vec<(String, i64)> = listed["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| {
            (
                record["id"].as_str().unwrap()[..1].to_owned(),
                record["version"].as_i64().unwrap(),
            )
        })
        .collect();
    versions.sort();
    assert_eq!(
        versions,
        [("1".into(), 5), ("2".into(), 5), ("3".into(), 3), ("4".into(), 2)]
    );
}

#[tokio::test]
async fn delete_loses_against_an_edit_it_has_not_seen() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let file = id('1');
    device.write(&vault, &file, 0, &tag('a'), b"one").await;
    device.write(&vault, &file, 1, &tag('a'), b"two").await;

    let stale = device.push(&vault, deletion(&file, 1, &tag('a'))).await;
    assert_eq!(stale["status"], "conflict");
    assert_eq!(stale["current"]["version"], 2);

    let deleted = device.push(&vault, deletion(&file, 2, &tag('a'))).await;
    assert_eq!(deleted["version"], 3);
    let listed = device.get_json(&format!("/vaults/{vault}/deleted")).await;
    assert_eq!(listed["files"][0]["id"], file);
    assert_eq!(listed["files"][0]["blob"], Value::Null);

    // An edit based on the delete brings the file back.
    assert_eq!(device.write(&vault, &file, 3, &tag('a'), b"back").await["version"], 4);
    assert_eq!(
        device.get_json(&format!("/vaults/{vault}/deleted")).await["files"],
        json!([])
    );

    let versions = device.get_json(&format!("/vaults/{vault}/files/{file}/versions")).await;
    let numbers: Vec<i64> = versions["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["version"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, [4, 3, 2, 1]);
    assert_eq!(versions["versions"][1]["deleted"], true);
}

#[tokio::test]
async fn invalid_changes_are_refused_one_by_one() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let blob = device.upload(&vault, b"x").await;

    let good = change(&id('1'), 0, &tag('a'), &blob, 1);
    let not_uploaded = change(&id('2'), 0, &tag('b'), &sha256(b"missing"), 1);
    let bad_id = change("nope", 0, &tag('c'), &blob, 1);
    let mut no_blob = change(&id('3'), 0, &tag('d'), &blob, 1);
    no_blob.as_object_mut().unwrap().remove("blob");
    let delete_unknown = deletion(&id('4'), 0, &tag('e'));

    let response = device
        .post(
            &format!("/vaults/{vault}/batch"),
            json!({ "changes": [not_uploaded, good, bad_id, no_blob, delete_unknown] }),
        )
        .await;
    let body: Value = response.json().await.unwrap();
    let statuses: Vec<&str> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["invalid", "ok", "invalid", "invalid", "invalid"]);
    assert_eq!(body["seq"], 1);
}

#[tokio::test]
async fn changes_come_in_order_and_in_pages() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;

    for (digit, content) in [('1', "a"), ('2', "b"), ('3', "c")] {
        device
            .write(&vault, &id(digit), 0, &tag(digit), content.as_bytes())
            .await;
    }
    // File 1 changes again, so it moves to the end of the feed.
    device.write(&vault, &id('1'), 1, &tag('1'), b"a2").await;

    let page = device
        .get_json(&format!("/vaults/{vault}/changes?since=0&limit=2"))
        .await;
    let ids = |page: &Value| -> Vec<String> {
        page["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(ids(&page), [id('2'), id('3')]);
    assert_eq!(page["more"], true);
    assert_eq!(page["next"], 3);
    assert_eq!(page["head"], 4);

    let rest = device.get_json(&format!("/vaults/{vault}/changes?since=3")).await;
    assert_eq!(ids(&rest), [id('1')]);
    assert_eq!(rest["changes"][0]["version"], 2);
    assert_eq!(rest["more"], false);
    assert_eq!(rest["next"], 4);

    let nothing = device.get_json(&format!("/vaults/{vault}/changes?since=4")).await;
    assert_eq!(nothing["changes"], json!([]));
    assert_eq!(nothing["next"], 4);
}

#[tokio::test]
async fn data_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let vault = id('a');
    let token;
    {
        let server = TestServer::start_with(config(&dir), tempfile::tempdir().unwrap()).await;
        let device = server.user_with_device("rey").await;
        device.create_vault(&vault).await;
        device.write(&vault, &id('1'), 0, &tag('a'), b"kept").await;
        token = device.token.clone();
    }
    let server = TestServer::start_with(config(&dir), tempfile::tempdir().unwrap()).await;
    let changes: Value = server
        .http
        .get(server.url(&format!("/vaults/{vault}/changes")))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(changes["changes"][0]["blob"], sha256(b"kept"));
    let blob = server
        .http
        .get(server.url(&format!("/vaults/{vault}/blobs/{}", sha256(b"kept"))))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(blob.bytes().await.unwrap().as_ref(), b"kept");
}

#[tokio::test]
async fn a_large_file_can_be_uploaded_in_parts() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let content: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
    let hash = sha256(&content);
    let put = |upload: &str, index: u32, bytes: &[u8]| {
        device
            .request(Method::PUT, &format!("/vaults/{vault}/uploads/{upload}/{index}"))
            .body(bytes.to_vec())
            .send()
    };
    let finish = |upload: &str, parts: u32, hash: &str| {
        device
            .request(Method::POST, &format!("/vaults/{vault}/uploads/{upload}"))
            .json(&json!({ "parts": parts, "hash": hash }))
            .send()
    };

    let begun: Value = device
        .post(&format!("/vaults/{vault}/uploads"), json!({}))
        .await
        .json()
        .await
        .unwrap();
    let upload = begun["id"].as_str().unwrap().to_owned();

    // Parts may arrive in any order, and a part sent again replaces the first try.
    assert_eq!(
        put(&upload, 2, &content[200_000..]).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        put(&upload, 0, b"a first try that was cut off").await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        put(&upload, 0, &content[..100_000]).await.unwrap().status(),
        StatusCode::OK
    );

    // What has arrived can be asked for, to carry on after an interruption.
    let so_far = device.get_json(&format!("/vaults/{vault}/uploads/{upload}")).await;
    assert_eq!(
        so_far["parts"],
        json!([{ "index": 0, "size": 100_000 }, { "index": 2, "size": 100_000 }])
    );
    // Not before every part is there.
    assert_eq!(
        finish(&upload, 3, &hash).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(&upload, 1, &content[100_000..200_000]).await.unwrap().status(),
        StatusCode::OK
    );
    // Not if what arrived is not what was meant.
    let wrong = finish(&upload, 3, &sha256(b"something else")).await.unwrap();
    assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);

    // The joined file was removed with the failed attempt, the parts are still there.
    let done = finish(&upload, 3, &hash).await.unwrap();
    assert_eq!(done.status(), StatusCode::OK);
    let done: Value = done.json().await.unwrap();
    assert_eq!(done["hash"], hash.as_str());
    assert_eq!(done["size"], 300_000);

    // It is a blob like any other, and the upload is gone.
    let back = device.get(&format!("/vaults/{vault}/blobs/{hash}")).await;
    assert_eq!(back.bytes().await.unwrap().as_ref(), content.as_slice());
    let pushed = device
        .push(&vault, change(&id('1'), 0, &tag('1'), &hash, content.len()))
        .await;
    assert_eq!(pushed["status"], "ok");
    assert_eq!(
        device.get(&format!("/vaults/{vault}/uploads/{upload}")).await.status(),
        StatusCode::NOT_FOUND
    );

    // A piece of a blob can be asked for.
    let piece = device
        .request(Method::GET, &format!("/vaults/{vault}/blobs/{hash}"))
        .header("range", "bytes=100000-100009")
        .send()
        .await
        .unwrap();
    assert_eq!(piece.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(piece.bytes().await.unwrap().as_ref(), &content[100_000..100_010]);
}

#[tokio::test]
async fn an_upload_in_parts_is_held_to_the_same_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = config(&dir);
    settings.max_file_bytes = 150_000;
    let server = TestServer::start_with(settings, dir).await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let begin = || async {
        let begun: Value = device
            .post(&format!("/vaults/{vault}/uploads"), json!({}))
            .await
            .json()
            .await
            .unwrap();
        begun["id"].as_str().unwrap().to_owned()
    };
    let put = |upload: String, index: u32, size: usize| {
        device
            .request(Method::PUT, &format!("/vaults/{vault}/uploads/{upload}/{index}"))
            .body(vec![7u8; size])
            .send()
    };

    // Larger than a file may be, all parts together.
    let upload = begin().await;
    assert_eq!(put(upload.clone(), 0, 100_000).await.unwrap().status(), StatusCode::OK);
    let over = put(upload.clone(), 1, 100_000).await.unwrap();
    assert_eq!(over.status(), StatusCode::PAYLOAD_TOO_LARGE);
    // Sending the first part again is not counted twice.
    assert_eq!(put(upload.clone(), 0, 120_000).await.unwrap().status(), StatusCode::OK);

    // Giving up removes what was sent.
    let gone = device
        .request(Method::DELETE, &format!("/vaults/{vault}/uploads/{upload}"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), StatusCode::OK);
    assert_eq!(put(upload, 0, 10).await.unwrap().status(), StatusCode::NOT_FOUND);

    // Another user cannot add to an upload, and an unknown one does not exist.
    let upload = begin().await;
    let other = server.user_with_device("sam").await;
    let theirs = other
        .request(Method::PUT, &format!("/vaults/{vault}/uploads/{upload}/0"))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(theirs.status(), StatusCode::NOT_FOUND);
    assert_eq!(put(id('f'), 0, 10).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(
        put("../../x".into(), 0, 10).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
}
