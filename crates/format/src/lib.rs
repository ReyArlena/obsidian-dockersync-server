//! Encryption format for Docker Sync vaults, version 1.
//!
//! The format is described in `docs/FORMAT.md`. This crate and the plugin's
//! TypeScript implementation are both checked against `spec/vectors/v1.json`.

mod blob;
mod envelope;
mod error;
mod keys;
mod meta;

pub use blob::{DEFAULT_CHUNK_SIZE, decrypt_blob, encrypt_blob, encrypt_blob_with};
pub use envelope::{Envelope, Kdf, KdfParams, Wrap, normalise_passphrase, unwrap_key, wrap_key, wrap_key_with};
pub use error::Error;
pub use keys::{SubKeys, VaultKey, content_tag, link_token};
pub use meta::{Meta, decrypt_meta, encrypt_meta, encrypt_meta_with};

/// Version of the encryption format.
pub const FORMAT_VERSION: u32 = 1;

pub const KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
/// File and vault ids are 16 random bytes, written as 32 hex characters.
pub const ID_LEN: usize = 16;

pub type Id = [u8; ID_LEN];
pub type Key = [u8; KEY_LEN];
pub type Nonce = [u8; NONCE_LEN];

/// Parses a 32 character hex id.
pub fn parse_id(text: &str) -> Result<Id, Error> {
    let mut id = [0u8; ID_LEN];
    hex::decode_to_slice(text, &mut id).map_err(|_| Error::BadId)?;
    Ok(id)
}

pub(crate) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("the system random source is unavailable");
    bytes
}

pub(crate) mod aead {
    use aes_gcm::Aes256Gcm;
    use aes_gcm::aead::{Aead, KeyInit, Payload};

    use crate::{Error, Key, Nonce};

    pub fn seal(key: &Key, nonce: &Nonce, aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let cipher = Aes256Gcm::new(key.into());
        cipher
            .encrypt(nonce.into(), Payload { msg: plaintext, aad })
            .expect("AES-GCM encryption does not fail for inputs of this size")
    }

    pub fn open(key: &Key, nonce: &Nonce, aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
        let cipher = Aes256Gcm::new(key.into());
        cipher
            .decrypt(nonce.into(), Payload { msg: ciphertext, aad })
            .map_err(|_| Error::Decrypt)
    }
}
