//! Changes to stored data must be detected, not decrypted into something else.

use dockersync_format::{
    Error, Id, KdfParams, Meta, VaultKey, decrypt_blob, decrypt_meta, encrypt_blob, encrypt_blob_with, encrypt_meta,
    unwrap_key, wrap_key,
};

const FILE_A: Id = [1; 16];
const FILE_B: Id = [2; 16];

fn sealed_chunk(plain_len: usize) -> usize {
    12 + plain_len + 16
}

#[test]
fn round_trips_content_of_many_sizes() {
    let keys = VaultKey::generate().sub_keys();
    let key = keys.file_key(&FILE_A);
    for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 100] {
        let plain: Vec<u8> = (0..len).map(|i| i as u8).collect();
        let blob = encrypt_blob_with(&key, &FILE_A, &plain, 16, |_| {
            let mut nonce = [0u8; 12];
            getrandom::fill(&mut nonce).unwrap();
            nonce
        });
        assert_eq!(decrypt_blob(&key, &FILE_A, &blob).unwrap(), plain, "length {len}");
    }
    let large = vec![7u8; 3 * 1024 * 1024 + 5];
    assert_eq!(
        decrypt_blob(&key, &FILE_A, &encrypt_blob(&key, &FILE_A, &large)).unwrap(),
        large
    );
}

#[test]
fn blob_for_another_file_is_rejected() {
    let keys = VaultKey::generate().sub_keys();
    // Same key on purpose: the file id in the associated data must still stop it.
    let key = keys.file_key(&FILE_A);
    let blob = encrypt_blob(&key, &FILE_A, b"secret");
    assert!(matches!(decrypt_blob(&key, &FILE_B, &blob), Err(Error::Decrypt)));
}

#[test]
fn dropped_reordered_and_flipped_chunks_are_rejected() {
    let keys = VaultKey::generate().sub_keys();
    let key = keys.file_key(&FILE_A);
    let plain: Vec<u8> = (0..48).collect();
    let blob = encrypt_blob_with(&key, &FILE_A, &plain, 16, |i| [i as u8; 12]);
    let chunk = sealed_chunk(16);

    // Last chunk removed.
    let truncated = &blob[..blob.len() - chunk];
    assert!(decrypt_blob(&key, &FILE_A, truncated).is_err());

    // First two chunks swapped.
    let mut swapped = blob.clone();
    let (a, b) = (8, 8 + chunk);
    let first = blob[a..b].to_vec();
    swapped[a..b].copy_from_slice(&blob[b..b + chunk]);
    swapped[b..b + chunk].copy_from_slice(&first);
    assert!(decrypt_blob(&key, &FILE_A, &swapped).is_err());

    // One bit changed.
    let mut flipped = blob.clone();
    flipped[20] ^= 1;
    assert!(decrypt_blob(&key, &FILE_A, &flipped).is_err());

    // Cut in the middle of a chunk.
    assert!(decrypt_blob(&key, &FILE_A, &blob[..blob.len() - 3]).is_err());
    assert!(matches!(decrypt_blob(&key, &FILE_A, b"nope"), Err(Error::Malformed)));
    assert!(matches!(
        decrypt_blob(&key, &FILE_A, b"XXXX\x10\0\0\0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        Err(Error::BadMagic)
    ));
}

#[test]
fn metadata_is_bound_to_its_file() {
    let keys = VaultKey::generate().sub_keys();
    let meta = Meta {
        path: "a.md".into(),
        mtime: 1,
        size: 2,
        tag: "t".into(),
        extra: Default::default(),
    };
    let sealed = encrypt_meta(&keys.meta, &FILE_A, &meta);
    assert_eq!(decrypt_meta(&keys.meta, &FILE_A, &sealed).unwrap(), meta);
    assert!(decrypt_meta(&keys.meta, &FILE_B, &sealed).is_err());
    assert!(decrypt_meta(&keys.content, &FILE_A, &sealed).is_err());
}

#[test]
fn envelope_needs_the_passphrase_and_the_vault_id() {
    let vault_key = VaultKey::generate();
    let params = KdfParams {
        m: 8 * 1024,
        t: 1,
        p: 1,
    };
    let envelope = wrap_key(&vault_key, "alpha bravo charlie", &FILE_A, params).unwrap();
    assert_eq!(
        unwrap_key(&envelope, "Alpha  bravo-charlie", &FILE_A)
            .unwrap()
            .as_bytes(),
        vault_key.as_bytes()
    );
    assert!(matches!(
        unwrap_key(&envelope, "alpha bravo delta", &FILE_A),
        Err(Error::Decrypt)
    ));
    assert!(matches!(
        unwrap_key(&envelope, "alpha bravo charlie", &FILE_B),
        Err(Error::Decrypt)
    ));
}
