use crate::{Error, Id, Key, NONCE_LEN, Nonce, TAG_LEN, aead, random};

const MAGIC: &[u8; 4] = b"DSB1";
const HEADER_LEN: usize = 8;

/// Plaintext bytes per chunk.
pub const DEFAULT_CHUNK_SIZE: u32 = 1024 * 1024;

/// Associated data of a chunk: file id, chunk index and whether it is the
/// last chunk. This stops chunks being moved between files, reordered or
/// dropped from the end without the tag check failing.
fn chunk_aad(file_id: &Id, index: u32, last: bool) -> Vec<u8> {
    let mut aad = Vec::with_capacity(file_id.len() + 5);
    aad.extend_from_slice(file_id);
    aad.extend_from_slice(&index.to_le_bytes());
    aad.push(u8::from(last));
    aad
}

/// Encrypts the content of a file.
pub fn encrypt_blob(file_key: &Key, file_id: &Id, plaintext: &[u8]) -> Vec<u8> {
    encrypt_blob_with(file_key, file_id, plaintext, DEFAULT_CHUNK_SIZE, |_| random())
}

/// Like [`encrypt_blob`] with a chosen chunk size and nonce per chunk index.
/// Only for test vectors: nonces must never repeat under one key.
pub fn encrypt_blob_with(
    file_key: &Key,
    file_id: &Id,
    plaintext: &[u8],
    chunk_size: u32,
    mut nonce_for: impl FnMut(u32) -> Nonce,
) -> Vec<u8> {
    assert!(chunk_size > 0, "chunk size must not be zero");
    let size = chunk_size as usize;
    // An empty file is one empty chunk, so that it still carries a tag.
    let count = plaintext.len().div_ceil(size).max(1);

    let mut out = Vec::with_capacity(HEADER_LEN + plaintext.len() + count * (NONCE_LEN + TAG_LEN));
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&chunk_size.to_le_bytes());

    for index in 0..count {
        let start = index * size;
        let end = (start + size).min(plaintext.len());
        let nonce = nonce_for(index as u32);
        let aad = chunk_aad(file_id, index as u32, index + 1 == count);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&aead::seal(file_key, &nonce, &aad, &plaintext[start..end]));
    }
    out
}

/// Decrypts the content of a file.
pub fn decrypt_blob(file_key: &Key, file_id: &Id, blob: &[u8]) -> Result<Vec<u8>, Error> {
    if blob.len() < HEADER_LEN {
        return Err(Error::Malformed);
    }
    if &blob[..4] != MAGIC {
        return Err(Error::BadMagic);
    }
    let chunk_size = u32::from_le_bytes(blob[4..8].try_into().expect("slice of 4 bytes")) as usize;
    if chunk_size == 0 {
        return Err(Error::Malformed);
    }
    let sealed_size = NONCE_LEN + chunk_size + TAG_LEN;
    let body = &blob[HEADER_LEN..];
    if body.len() < NONCE_LEN + TAG_LEN {
        return Err(Error::Malformed);
    }

    let mut out = Vec::with_capacity(body.len());
    let mut offset = 0;
    let mut index: u32 = 0;
    while offset < body.len() {
        let end = (offset + sealed_size).min(body.len());
        let chunk = &body[offset..end];
        if chunk.len() < NONCE_LEN + TAG_LEN {
            return Err(Error::Malformed);
        }
        let last = end == body.len();
        let nonce: Nonce = chunk[..NONCE_LEN].try_into().expect("slice of 12 bytes");
        let aad = chunk_aad(file_id, index, last);
        out.extend_from_slice(&aead::open(file_key, &nonce, &aad, &chunk[NONCE_LEN..])?);
        offset = end;
        index = index.checked_add(1).ok_or(Error::Malformed)?;
    }
    Ok(out)
}
