use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{Id, KEY_LEN, Key, random};

const INFO_PREFIX: &str = "dockersync/v1/";

/// The 32 byte key everything in a vault is derived from.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct VaultKey(Key);

impl VaultKey {
    pub fn generate() -> Self {
        Self(random())
    }

    pub fn from_bytes(bytes: Key) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &Key {
        &self.0
    }

    pub fn sub_keys(&self) -> SubKeys {
        SubKeys {
            meta: derive(&self.0, b"meta"),
            content: derive(&self.0, b"content"),
            tag: derive(&self.0, b"tag"),
            path: derive(&self.0, b"path"),
            link: derive(&self.0, b"link"),
        }
    }
}

/// Keys derived from the vault key, one per purpose.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SubKeys {
    /// Encrypts file metadata.
    pub meta: Key,
    /// Parent of the per-file content keys.
    pub content: Key,
    /// HMAC key for content tags.
    pub tag: Key,
    /// HMAC key for path tags (computed by clients only).
    pub path: Key,
    /// HMAC key for the link tokens used on share pages.
    pub link: Key,
}

impl SubKeys {
    /// Key that encrypts the content of one file.
    pub fn file_key(&self, file_id: &Id) -> Key {
        let mut label = b"file/".to_vec();
        label.extend_from_slice(file_id);
        derive(&self.content, &label)
    }
}

/// HKDF-SHA256 with an empty salt and the info `dockersync/v1/<label>`.
fn derive(key: &Key, label: &[u8]) -> Key {
    let mut info = INFO_PREFIX.as_bytes().to_vec();
    info.extend_from_slice(label);
    let mut out = [0u8; KEY_LEN];
    Hkdf::<Sha256>::new(None, key)
        .expand(&info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 output length");
    out
}

/// HMAC-SHA256 of a file's plaintext, as lowercase hex. Clients compare tags
/// to tell whether two versions have the same content.
pub fn content_tag(tag_key: &Key, plaintext: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(tag_key).expect("HMAC accepts keys of any length");
    mac.update(plaintext);
    hex::encode(mac.finalize().into_bytes())
}

/// Token that share pages use to link to a note: the first 16 bytes of
/// HMAC-SHA256 of the file id, as lowercase hex. Stable for a file, and
/// meaningless without the vault key.
pub fn link_token(link_key: &Key, file_id: &Id) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(link_key).expect("HMAC accepts keys of any length");
    mac.update(file_id);
    hex::encode(&mac.finalize().into_bytes()[..16])
}
