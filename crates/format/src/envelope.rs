use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::{Error, FORMAT_VERSION, Id, KEY_LEN, Key, NONCE_LEN, Nonce, VaultKey, aead, random};

const AAD_PREFIX: &[u8] = b"dockersync/v1/vault-key";
const KDF_ALG: &str = "argon2id";
const WRAP_ALG: &str = "aes-256-gcm";

/// The wrapped vault key as stored on the server. The server treats it as
/// opaque data: it cannot be opened without the passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub v: u32,
    pub kdf: Kdf,
    pub wrap: Wrap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kdf {
    pub alg: String,
    /// Memory in KiB.
    pub m: u32,
    /// Passes.
    pub t: u32,
    /// Lanes.
    pub p: u32,
    /// Base64.
    pub salt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wrap {
    pub alg: String,
    /// Base64.
    pub nonce: String,
    /// Base64, ciphertext followed by the 16 byte tag.
    pub ct: String,
}

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m: u32,
    pub t: u32,
    pub p: u32,
}

impl Default for KdfParams {
    /// 32 MiB, 3 passes, 1 lane. Passphrases are generated (six random words),
    /// so the cost is kept low enough for phones.
    fn default() -> Self {
        Self {
            m: 32 * 1024,
            t: 3,
            p: 1,
        }
    }
}

/// Lowercases the passphrase and joins its words with single spaces, so that
/// extra spaces, hyphens or capitals typed by the user do not matter.
pub fn normalise_passphrase(passphrase: &str) -> String {
    passphrase
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn derive_wrapping_key(passphrase: &str, salt: &[u8], params: KdfParams) -> Result<Key, Error> {
    let params = Params::new(params.m, params.t, params.p, Some(KEY_LEN)).map_err(|_| Error::BadKdfParams)?;
    let mut normalised = normalise_passphrase(passphrase);
    let mut key = [0u8; KEY_LEN];
    let result = Argon2::new(Algorithm::Argon2id, Version::V0x13, params).hash_password_into(
        normalised.as_bytes(),
        salt,
        &mut key,
    );
    normalised.zeroize();
    result.map_err(|_| Error::BadKdfParams)?;
    Ok(key)
}

fn aad(vault_id: &Id) -> Vec<u8> {
    let mut aad = AAD_PREFIX.to_vec();
    aad.extend_from_slice(vault_id);
    aad
}

/// Wraps the vault key with a key derived from the passphrase.
pub fn wrap_key(vault_key: &VaultKey, passphrase: &str, vault_id: &Id, params: KdfParams) -> Result<Envelope, Error> {
    wrap_key_with(vault_key, passphrase, vault_id, params, &random::<16>(), &random())
}

/// Like [`wrap_key`] with a chosen salt and nonce. Only for test vectors.
pub fn wrap_key_with(
    vault_key: &VaultKey,
    passphrase: &str,
    vault_id: &Id,
    params: KdfParams,
    salt: &[u8],
    nonce: &Nonce,
) -> Result<Envelope, Error> {
    let mut wrapping_key = derive_wrapping_key(passphrase, salt, params)?;
    let ct = aead::seal(&wrapping_key, nonce, &aad(vault_id), vault_key.as_bytes());
    wrapping_key.zeroize();
    Ok(Envelope {
        v: FORMAT_VERSION,
        kdf: Kdf {
            alg: KDF_ALG.into(),
            m: params.m,
            t: params.t,
            p: params.p,
            salt: B64.encode(salt),
        },
        wrap: Wrap {
            alg: WRAP_ALG.into(),
            nonce: B64.encode(nonce),
            ct: B64.encode(ct),
        },
    })
}

/// Opens an envelope. Fails with [`Error::Decrypt`] if the passphrase is wrong.
pub fn unwrap_key(envelope: &Envelope, passphrase: &str, vault_id: &Id) -> Result<VaultKey, Error> {
    if envelope.v != FORMAT_VERSION {
        return Err(Error::UnsupportedVersion(envelope.v));
    }
    if envelope.kdf.alg != KDF_ALG {
        return Err(Error::UnsupportedAlgorithm(envelope.kdf.alg.clone()));
    }
    if envelope.wrap.alg != WRAP_ALG {
        return Err(Error::UnsupportedAlgorithm(envelope.wrap.alg.clone()));
    }
    let salt = B64.decode(&envelope.kdf.salt).map_err(|_| Error::BadBase64)?;
    let nonce: Nonce = B64
        .decode(&envelope.wrap.nonce)
        .map_err(|_| Error::BadBase64)?
        .try_into()
        .map_err(|_| Error::Malformed)?;
    debug_assert_eq!(nonce.len(), NONCE_LEN);
    let ct = B64.decode(&envelope.wrap.ct).map_err(|_| Error::BadBase64)?;

    let params = KdfParams {
        m: envelope.kdf.m,
        t: envelope.kdf.t,
        p: envelope.kdf.p,
    };
    let mut wrapping_key = derive_wrapping_key(passphrase, &salt, params)?;
    let opened = aead::open(&wrapping_key, &nonce, &aad(vault_id), &ct);
    wrapping_key.zeroize();
    let key: Key = opened?.try_into().map_err(|_| Error::Malformed)?;
    Ok(VaultKey::from_bytes(key))
}
