//! Builds the test vectors from fixed inputs and checks them against
//! `spec/vectors/v1.json`. The plugin's TypeScript implementation is checked
//! against the same file.
//!
//! To write the file again after a deliberate format change:
//! `UPDATE_VECTORS=1 cargo test -p dockersync-format --test vectors`

use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use dockersync_format::{
    Envelope, Id, KdfParams, Key, Meta, Nonce, VaultKey, content_tag, decrypt_blob, decrypt_meta, encrypt_blob_with,
    encrypt_meta_with, link_token, normalise_passphrase, parse_id, unwrap_key, wrap_key_with,
};
use serde_json::{Value, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spec/vectors/v1.json")
}

/// `count` bytes counting up from `start`.
fn bytes<const N: usize>(start: u8) -> [u8; N] {
    std::array::from_fn(|i| start.wrapping_add(i as u8))
}

fn nonce_for(seed: u8, index: u32) -> Nonce {
    let mut nonce: Nonce = bytes(seed);
    nonce[..4].copy_from_slice(&index.to_le_bytes());
    nonce
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + 3) as u8).collect()
}

fn build() -> Value {
    let vault_key = VaultKey::from_bytes(bytes(0x00));
    let vault_id: Id = bytes(0xa0);
    let keys = vault_key.sub_keys();

    let file_ids: [Id; 2] = [bytes(0x10), bytes(0xf0)];
    let file_keys: Vec<Value> = file_ids
        .iter()
        .map(|id| {
            json!({
                "file_id": hex::encode(id),
                "key": hex::encode(keys.file_key(id)),
                "link_token": link_token(&keys.link, id),
            })
        })
        .collect();

    let passphrases: Vec<Value> = [
        "correct horse battery staple amber fox",
        "  Correct  HORSE-battery_staple\tamber\nfox ",
        "drop-down felt-tip yo-yo",
    ]
    .iter()
    .map(|input| json!({ "input": input, "normalised": normalise_passphrase(input) }))
    .collect();

    let envelope_cases = [
        (
            "correct horse battery staple amber fox",
            KdfParams::default(),
            0x30u8,
            0x50u8,
        ),
        (
            "  Correct  HORSE-battery_staple\tamber\nfox ",
            KdfParams {
                m: 8 * 1024,
                t: 1,
                p: 1,
            },
            0x31,
            0x51,
        ),
    ];
    let envelopes: Vec<Value> = envelope_cases
        .iter()
        .map(|(passphrase, params, salt_seed, nonce_seed)| {
            let salt: [u8; 16] = bytes(*salt_seed);
            let envelope =
                wrap_key_with(&vault_key, passphrase, &vault_id, *params, &salt, &bytes(*nonce_seed)).unwrap();
            json!({ "passphrase": passphrase, "envelope": envelope })
        })
        .collect();

    let tag_inputs: [&[u8]; 3] = [b"", b"hello", "# Caf\u{e9}\n\nna\u{ef}ve \u{1f600}\n".as_bytes()];
    let content_tags: Vec<Value> = tag_inputs
        .iter()
        .map(|plain| json!({ "plaintext": B64.encode(plain), "tag": content_tag(&keys.tag, plain) }))
        .collect();

    // (name, file id, chunk size, plaintext)
    let blob_cases: Vec<(&str, Id, u32, Vec<u8>)> = vec![
        ("empty", file_ids[0], 16, vec![]),
        ("shorter than a chunk", file_ids[0], 16, pattern(5)),
        ("exactly one chunk", file_ids[0], 16, pattern(16)),
        ("two chunks and a part", file_ids[1], 16, pattern(40)),
        ("exactly two chunks", file_ids[1], 16, pattern(32)),
        (
            "default chunk size",
            file_ids[1],
            1024 * 1024,
            b"# Note\n\nSome text.\n".to_vec(),
        ),
    ];
    let blobs: Vec<Value> = blob_cases
        .iter()
        .enumerate()
        .map(|(case, (name, file_id, chunk_size, plaintext))| {
            let seed = 0x60 + case as u8;
            let key = keys.file_key(file_id);
            let mut nonces = Vec::new();
            let blob = encrypt_blob_with(&key, file_id, plaintext, *chunk_size, |index| {
                let nonce = nonce_for(seed, index);
                nonces.push(hex::encode(nonce));
                nonce
            });
            json!({
                "name": name,
                "file_id": hex::encode(file_id),
                "chunk_size": chunk_size,
                "plaintext": B64.encode(plaintext),
                "nonces": nonces,
                "blob": B64.encode(blob),
            })
        })
        .collect();

    let meta_cases = [
        Meta {
            path: "Folder/Note.md".into(),
            mtime: 1_765_000_000_000,
            size: 19,
            tag: content_tag(&keys.tag, b"# Note\n\nSome text.\n"),
            extra: Default::default(),
        },
        Meta {
            path: "Caf\u{e9}/na\u{ef}ve \u{1f600}.md".into(),
            mtime: 0,
            size: 0,
            tag: content_tag(&keys.tag, b""),
            extra: serde_json::from_value(json!({ "future": { "kept": true } })).unwrap(),
        },
    ];
    let metas: Vec<Value> = meta_cases
        .iter()
        .enumerate()
        .map(|(case, meta)| {
            let file_id = file_ids[case % 2];
            let nonce: Nonce = bytes(0x80 + case as u8);
            json!({
                "file_id": hex::encode(file_id),
                "nonce": hex::encode(nonce),
                "meta": meta,
                "encrypted": encrypt_meta_with(&keys.meta, &file_id, meta, &nonce),
            })
        })
        .collect();

    json!({
        "format": 1,
        "vault_key": hex::encode(vault_key.as_bytes()),
        "vault_id": hex::encode(vault_id),
        "sub_keys": {
            "meta": hex::encode(keys.meta),
            "content": hex::encode(keys.content),
            "tag": hex::encode(keys.tag),
            "path": hex::encode(keys.path),
            "link": hex::encode(keys.link),
        },
        "file_keys": file_keys,
        "passphrases": passphrases,
        "envelopes": envelopes,
        "content_tags": content_tags,
        "blobs": blobs,
        "metas": metas,
    })
}

fn key_from(value: &Value) -> Key {
    let mut key = [0u8; 32];
    hex::decode_to_slice(value.as_str().unwrap(), &mut key).unwrap();
    key
}

#[test]
fn vectors_file_matches_this_implementation() {
    let built = build();
    let path = vectors_path();
    if std::env::var_os("UPDATE_VECTORS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string_pretty(&built).unwrap() + "\n").unwrap();
    }
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("spec/vectors/v1.json")).unwrap();
    assert_eq!(
        stored, built,
        "spec/vectors/v1.json is out of date, see the top of this file"
    );
}

#[test]
fn stored_vectors_decrypt() {
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(vectors_path()).unwrap()).unwrap();
    let vault_key = VaultKey::from_bytes(key_from(&stored["vault_key"]));
    let vault_id = parse_id(stored["vault_id"].as_str().unwrap()).unwrap();
    let keys = vault_key.sub_keys();

    for case in stored["envelopes"].as_array().unwrap() {
        let envelope: Envelope = serde_json::from_value(case["envelope"].clone()).unwrap();
        let passphrase = case["passphrase"].as_str().unwrap();
        let opened = unwrap_key(&envelope, passphrase, &vault_id).unwrap();
        assert_eq!(opened.as_bytes(), vault_key.as_bytes());
        assert!(unwrap_key(&envelope, "wrong words entirely", &vault_id).is_err());
    }

    for case in stored["blobs"].as_array().unwrap() {
        let file_id = parse_id(case["file_id"].as_str().unwrap()).unwrap();
        let blob = B64.decode(case["blob"].as_str().unwrap()).unwrap();
        let plaintext = decrypt_blob(&keys.file_key(&file_id), &file_id, &blob).unwrap();
        assert_eq!(
            B64.encode(plaintext),
            case["plaintext"].as_str().unwrap(),
            "{}",
            case["name"]
        );
    }

    for case in stored["metas"].as_array().unwrap() {
        let file_id = parse_id(case["file_id"].as_str().unwrap()).unwrap();
        let meta = decrypt_meta(&keys.meta, &file_id, case["encrypted"].as_str().unwrap()).unwrap();
        assert_eq!(serde_json::to_value(meta).unwrap(), case["meta"]);
    }
}
