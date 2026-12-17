mod common;

use common::{Device, TestServer, deletion, id, sha256, tag};
use dockersync::util::now_ms;
use dockersync::{check, export, prune};
use dockersync_format::{KdfParams, Meta, VaultKey, content_tag, encrypt_blob, encrypt_meta, parse_id, wrap_key};
use reqwest::StatusCode;
use serde_json::{Value, json};

const DAY: i64 = 24 * 60 * 60 * 1000;
const PASSPHRASE: &str = "amber basket cedar dune ember fjord";

/// Moves the creation time of a version (and of its blob) into the past.
fn age_version(server: &TestServer, vault: &str, file: &str, version: i64, age: i64) {
    let (vault, file) = (vault.to_owned(), file.to_owned());
    server
        .running
        .state
        .db
        .run_blocking(|conn| {
            conn.execute(
                "UPDATE versions SET created_at = created_at - ?4 WHERE vault_id = ?1 AND file_id = ?2 AND version = ?3",
                rusqlite::params![vault, file, version, age],
            )?;
            conn.execute("UPDATE blobs SET created_at = created_at - ?2 WHERE vault_id = ?1", rusqlite::params![vault, age])?;
            Ok(())
        })
        .unwrap();
}

async fn kept_versions(device: &Device<'_>, vault: &str, file: &str) -> Vec<i64> {
    let body = device.get_json(&format!("/vaults/{vault}/files/{file}/versions")).await;
    body["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["version"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn old_versions_and_their_blobs_are_removed() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let file = id('1');
    for (base, content) in [(0, "one"), (1, "two"), (2, "three")] {
        device.write(&vault, &file, base, &tag('a'), content.as_bytes()).await;
    }
    // Version 1 was replaced 39 days ago, version 2 two days ago. History is 30 days.
    age_version(&server, &vault, &file, 1, 40 * DAY);
    age_version(&server, &vault, &file, 2, 39 * DAY);
    age_version(&server, &vault, &file, 3, 2 * DAY);

    let report = prune::run(&server.running.state, now_ms()).await.unwrap();
    assert_eq!(
        report,
        prune::Report {
            versions: 1,
            blobs: 1,
            shares: 0
        }
    );
    assert_eq!(kept_versions(&device, &vault, &file).await, [3, 2]);
    for (content, status) in [
        ("one", StatusCode::NOT_FOUND),
        ("two", StatusCode::OK),
        ("three", StatusCode::OK),
    ] {
        let blob = device
            .get(&format!("/vaults/{vault}/blobs/{}", sha256(content.as_bytes())))
            .await;
        assert_eq!(blob.status(), status, "{content}");
    }

    // Nothing more to do the second time.
    assert_eq!(
        prune::run(&server.running.state, now_ms()).await.unwrap(),
        prune::Report::default()
    );
}

#[tokio::test]
async fn the_base_of_a_device_that_is_behind_survives() {
    let server = TestServer::start().await;
    let key = server.add_user("rey");
    let laptop = server.sign_in("rey", &key, "laptop").await;
    let phone = server.sign_in("rey", &key, "phone").await;
    let vault = id('a');
    laptop.create_vault(&vault).await;
    let file = id('1');

    laptop.write(&vault, &file, 0, &tag('a'), b"one").await;
    laptop.write(&vault, &file, 1, &tag('a'), b"two").await;
    // The phone pulls everything, confirms it, and then goes offline.
    let pulled = phone.get_json(&format!("/vaults/{vault}/changes")).await;
    phone
        .get_json(&format!("/vaults/{vault}/changes?since={}", pulled["next"]))
        .await;
    for (base, content) in [(2, "three"), (3, "four"), (4, "five")] {
        laptop.write(&vault, &file, base, &tag('a'), content.as_bytes()).await;
    }

    // All within the same ten minutes: without the phone only version 4 and the current one would stay.
    prune::run(&server.running.state, now_ms() + 1000).await.unwrap();
    let kept = kept_versions(&laptop, &vault, &file).await;
    assert!(kept.contains(&5) && kept.contains(&2), "kept {kept:?}");
    assert!(!kept.contains(&1) && !kept.contains(&3), "kept {kept:?}");
}

#[tokio::test]
async fn a_blob_uploaded_but_not_pushed_is_removed_after_a_day() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    let hash = device.upload(&vault, b"never pushed").await;

    assert_eq!(prune::run(&server.running.state, now_ms()).await.unwrap().blobs, 0);
    assert_eq!(
        prune::run(&server.running.state, now_ms() + 2 * DAY)
            .await
            .unwrap()
            .blobs,
        1
    );
    assert_eq!(
        device.get(&format!("/vaults/{vault}/blobs/{hash}")).await.status(),
        StatusCode::NOT_FOUND
    );
    assert!(!server.running.state.blobs.path(&vault, &hash).exists());
}

/// Encrypts a file the way the plugin does and pushes it.
async fn push_encrypted(
    device: &Device<'_>,
    vault: &str,
    key: &VaultKey,
    file: &str,
    path: &str,
    content: &[u8],
) -> Value {
    let keys = key.sub_keys();
    let file_id = parse_id(file).unwrap();
    let blob = encrypt_blob(&keys.file_key(&file_id), &file_id, content);
    let hash = device.upload(vault, &blob).await;
    let meta = Meta {
        path: path.to_owned(),
        mtime: 1_765_000_000_000,
        size: content.len() as u64,
        tag: content_tag(&keys.tag, content),
        extra: Default::default(),
    };
    let change = json!({
        "id": file,
        "base_version": 0,
        "path_tag": sha256(path.as_bytes()),
        "meta": encrypt_meta(&keys.meta, &file_id, &meta),
        "blob": hash,
        "size": blob.len(),
    });
    device.push(vault, change).await
}

#[tokio::test]
async fn export_decrypts_a_vault_without_the_plugin() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    let vault_key = VaultKey::generate();
    let params = KdfParams {
        m: 8 * 1024,
        t: 1,
        p: 1,
    };
    let envelope = wrap_key(&vault_key, PASSPHRASE, &parse_id(&vault).unwrap(), params).unwrap();
    let created = device
        .post(
            "/vaults",
            json!({ "id": vault, "label": "Notes", "envelope": envelope }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::OK);

    let large = vec![42u8; 2 * 1024 * 1024 / 4];
    push_encrypted(&device, &vault, &vault_key, &id('1'), "Welcome.md", b"# Welcome\n").await;
    push_encrypted(
        &device,
        &vault,
        &vault_key,
        &id('2'),
        "Projects/Caf\u{e9}/plan.md",
        "na\u{ef}ve".as_bytes(),
    )
    .await;
    push_encrypted(&device, &vault, &vault_key, &id('3'), "empty.md", b"").await;
    push_encrypted(&device, &vault, &vault_key, &id('4'), "files/large.bin", &large).await;
    push_encrypted(&device, &vault, &vault_key, &id('5'), "gone.md", b"deleted").await;
    device.push(&vault, deletion(&id('5'), 1, &sha256(b"gone.md"))).await;
    // A path that tries to leave the output folder is skipped, not followed.
    push_encrypted(&device, &vault, &vault_key, &id('6'), "../escape.md", b"no").await;

    let state = &server.running.state;
    assert_eq!(export::find_vault(&state.db, "rey", "notes").unwrap(), vault);
    assert_eq!(export::find_vault(&state.db, "rey", &vault).unwrap(), vault);
    assert!(export::find_vault(&state.db, "rey", "other").is_err());

    let out = tempfile::tempdir().unwrap();
    let wrong = export::export(
        &state.db,
        &state.blobs,
        &vault,
        "six entirely different wrong words",
        out.path(),
    );
    assert_eq!(wrong.unwrap_err(), "wrong passphrase");

    let target = out.path().join("vault");
    // Typed with different spacing and capitals, as a person might.
    let report = export::export(
        &state.db,
        &state.blobs,
        &vault,
        " Amber basket CEDAR dune-ember fjord ",
        &target,
    )
    .unwrap();
    assert_eq!(report.written, 4);
    assert_eq!(report.failed.len(), 1);
    assert!(report.failed[0].contains("unsafe path"));

    let read = |path: &str| std::fs::read(target.join(path)).unwrap();
    assert_eq!(read("Welcome.md"), b"# Welcome\n");
    assert_eq!(read("Projects/Caf\u{e9}/plan.md"), "na\u{ef}ve".as_bytes());
    assert_eq!(read("empty.md"), b"");
    assert_eq!(read("files/large.bin"), large);
    assert!(!target.join("gone.md").exists());
    assert!(!out.path().join("escape.md").exists());
    let modified = std::fs::metadata(target.join("Welcome.md"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(
        modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_millis(),
        1_765_000_000_000
    );
}

#[tokio::test]
async fn check_finds_damaged_and_missing_blobs() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let vault = id('a');
    device.create_vault(&vault).await;
    device.write(&vault, &id('1'), 0, &tag('a'), b"healthy").await;
    device.write(&vault, &id('2'), 0, &tag('b'), b"damaged").await;
    device.write(&vault, &id('3'), 0, &tag('c'), b"missing").await;
    let state = &server.running.state;

    let clean = check::check(&state.db, &state.blobs).unwrap();
    assert_eq!((clean.blobs, clean.problems.len()), (3, 0));

    std::fs::write(state.blobs.path(&vault, &sha256(b"damaged")), b"damagee").unwrap();
    std::fs::remove_file(state.blobs.path(&vault, &sha256(b"missing"))).unwrap();
    let report = check::check(&state.db, &state.blobs).unwrap();
    assert_eq!(report.problems.len(), 2, "{:?}", report.problems);
    assert!(report.problems.iter().any(|p| p.contains("is damaged")));
}
