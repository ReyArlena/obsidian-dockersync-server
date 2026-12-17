//! Notes published as public web pages.
//!
//! A share is a folder of plain files:
//!
//! ```text
//! shares/<share id>/meta.json     title, note version, time
//! shares/<share id>/index.html    the note as an HTML fragment
//! shares/<share id>/a/<name>      images and other embedded files
//! shares/_links/<link token>      the share id a link between notes leads to
//! ```
//!
//! [`site`] serves them and needs nothing but that folder: no database, no
//! tokens, no encrypted files. [`store`] is the only code that writes them.

pub mod page;
pub mod site;
pub mod store;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Folder under the shares folder that maps link tokens to share ids.
const LINKS_DIR: &str = "_links";
const ASSETS_DIR: &str = "a";
const META_FILE: &str = "meta.json";
const PAGE_FILE: &str = "index.html";

/// What kinds of file a page may embed, by extension.
const ASSET_EXTENSIONS: [&str; 20] = [
    "png", "jpg", "jpeg", "gif", "webp", "avif", "bmp", "svg", "mp3", "wav", "m4a", "ogg", "flac", "3gp", "mp4",
    "webm", "ogv", "mov", "mkv", "pdf",
];

/// What the share server knows about a published page.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Meta {
    pub title: String,
    /// Version of the note the page was made from.
    pub version: i64,
    /// When the page was published, in milliseconds since the Unix epoch.
    pub updated: i64,
}

pub fn shares_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("shares")
}

/// A share id: 22 characters of URL-safe base64, so 128 random bits.
pub fn valid_share_id(id: &str) -> bool {
    id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A link token: 32 lowercase hex characters.
pub fn valid_link(token: &str) -> bool {
    token.len() == 32 && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// An asset name: 32 lowercase hex characters, a dot, and a known extension.
pub fn valid_asset_name(name: &str) -> bool {
    match name.split_once('.') {
        Some((stem, extension)) => valid_link(stem) && ASSET_EXTENSIONS.contains(&extension),
        None => false,
    }
}
