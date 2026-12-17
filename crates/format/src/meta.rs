use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use crate::{Error, Id, Key, NONCE_LEN, Nonce, TAG_LEN, aead, random};

const AAD_PREFIX: &[u8] = b"dockersync/v1/meta";

/// What the server must not see about a file version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    /// Path inside the vault, with `/` separators.
    pub path: String,
    /// Modified time in milliseconds since the Unix epoch.
    pub mtime: i64,
    /// Size of the plaintext in bytes.
    pub size: u64,
    /// Content tag, see [`crate::content_tag`].
    pub tag: String,
    /// Fields added by newer clients are kept when a version is rewritten.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn aad(file_id: &Id) -> Vec<u8> {
    let mut aad = AAD_PREFIX.to_vec();
    aad.extend_from_slice(file_id);
    aad
}

/// Encrypts metadata to base64 of nonce, ciphertext and tag.
pub fn encrypt_meta(meta_key: &Key, file_id: &Id, meta: &Meta) -> String {
    encrypt_meta_with(meta_key, file_id, meta, &random())
}

/// Like [`encrypt_meta`] with a chosen nonce. Only for test vectors.
pub fn encrypt_meta_with(meta_key: &Key, file_id: &Id, meta: &Meta, nonce: &Nonce) -> String {
    let json = serde_json::to_vec(meta).expect("metadata serialises to JSON");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&aead::seal(meta_key, nonce, &aad(file_id), &json));
    B64.encode(out)
}

pub fn decrypt_meta(meta_key: &Key, file_id: &Id, encoded: &str) -> Result<Meta, Error> {
    let raw = B64.decode(encoded).map_err(|_| Error::BadBase64)?;
    if raw.len() < NONCE_LEN + TAG_LEN {
        return Err(Error::Malformed);
    }
    let nonce: Nonce = raw[..NONCE_LEN].try_into().expect("slice of 12 bytes");
    let json = aead::open(meta_key, &nonce, &aad(file_id), &raw[NONCE_LEN..])?;
    serde_json::from_slice(&json).map_err(|e| Error::BadMeta(e.to_string()))
}
