//! Encrypted file contents on disk, one folder per vault.

use std::path::{Path, PathBuf};

use axum::body::Body;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::error::{ApiError, ApiResult};
use crate::util::new_secret;

#[derive(Debug, Clone)]
pub struct BlobStore {
    root: PathBuf,
}

pub struct Stored {
    pub hash: String,
    pub size: u64,
}

/// One part of an upload that is sent in several requests.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Part {
    pub index: u32,
    pub size: u64,
}

/// A part is at most this large, so each request stays well below what
/// proxies allow (Cloudflare: 100 MB).
pub const MAX_PART_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PARTS: u32 = 10_000;
const UPLOADS_DIR: &str = "uploads";

impl BlobStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("vaults"),
        }
    }

    fn vault_dir(&self, vault_id: &str) -> PathBuf {
        self.root.join(vault_id)
    }

    /// Path of a blob. `vault_id` and `hash` must already be checked hex.
    pub fn path(&self, vault_id: &str, hash: &str) -> PathBuf {
        self.vault_dir(vault_id).join("blobs").join(&hash[..2]).join(hash)
    }

    /// Streams a request body to disk and names it after its SHA-256.
    pub async fn store(&self, vault_id: &str, body: Body, max_bytes: u64) -> ApiResult<Stored> {
        let tmp_dir = self.vault_dir(vault_id).join("tmp");
        tokio::fs::create_dir_all(&tmp_dir).await?;
        let tmp = tmp_dir.join(new_secret("upload-"));

        let result = self.write_stream(&tmp, body, max_bytes).await;
        let stored = match result {
            Ok(stored) => stored,
            Err(error) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(error);
            }
        };

        let target = self.path(vault_id, &stored.hash);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::rename(&tmp, &target).await?;
        Ok(stored)
    }

    async fn write_stream(&self, path: &Path, body: Body, max_bytes: u64) -> ApiResult<Stored> {
        let mut file = tokio::fs::File::create(path).await?;
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| ApiError::bad(format!("upload was interrupted: {e}")))?;
            size += chunk.len() as u64;
            if size > max_bytes {
                return Err(ApiError::TooLarge);
            }
            hasher.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.sync_all().await?;
        Ok(Stored {
            hash: hex::encode(hasher.finalize()),
            size,
        })
    }

    // Uploads in parts

    fn upload_dir(&self, vault_id: &str, upload_id: &str) -> PathBuf {
        self.vault_dir(vault_id).join(UPLOADS_DIR).join(upload_id)
    }

    /// Starts an upload that arrives in parts. `upload_id` must be checked hex.
    pub async fn begin_upload(&self, vault_id: &str, upload_id: &str) -> ApiResult<()> {
        tokio::fs::create_dir_all(self.upload_dir(vault_id, upload_id)).await?;
        Ok(())
    }

    /// The parts of an upload that have arrived, in order. None if there is no such upload.
    pub async fn upload_parts(&self, vault_id: &str, upload_id: &str) -> ApiResult<Option<Vec<Part>>> {
        let mut entries = match tokio::fs::read_dir(self.upload_dir(vault_id, upload_id)).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut parts = Vec::new();
        while let Some(entry) = entries.next_entry().await? {
            // Anything else in the folder is a part that is still arriving.
            if let Some(index) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) {
                parts.push(Part {
                    index,
                    size: entry.metadata().await?.len(),
                });
            }
        }
        parts.sort_by_key(|part| part.index);
        Ok(Some(parts))
    }

    /// Stores one part. Sending a part again replaces it, which is how an
    /// interrupted upload carries on. `room` is how much the whole upload
    /// may still grow.
    pub async fn store_part(
        &self,
        vault_id: &str,
        upload_id: &str,
        index: u32,
        body: Body,
        room: u64,
    ) -> ApiResult<Part> {
        let dir = self.upload_dir(vault_id, upload_id);
        let tmp = dir.join(new_secret("part-"));
        let stored = match self.write_stream(&tmp, body, room.min(MAX_PART_BYTES)).await {
            Ok(stored) => stored,
            Err(error) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(error);
            }
        };
        tokio::fs::rename(&tmp, dir.join(index.to_string())).await?;
        Ok(Part {
            index,
            size: stored.size,
        })
    }

    /// Joins parts `0..count` into one blob and ends the upload. If the
    /// result does not have the hash `expected`, nothing is stored and the
    /// parts stay, so the one that went wrong can be sent again.
    pub async fn finish_upload(
        &self,
        vault_id: &str,
        upload_id: &str,
        count: u32,
        expected: &str,
        max_bytes: u64,
    ) -> ApiResult<Stored> {
        let dir = self.upload_dir(vault_id, upload_id);
        let joined = dir.join("joined");
        let result = async {
            let mut out = tokio::fs::File::create(&joined).await?;
            let mut hasher = Sha256::new();
            let mut size: u64 = 0;
            let mut buffer = vec![0u8; 256 * 1024];
            for index in 0..count {
                let mut part = match tokio::fs::File::open(dir.join(index.to_string())).await {
                    Ok(part) => part,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        return Err(ApiError::bad(format!("part {index} has not been uploaded")));
                    }
                    Err(error) => return Err(error.into()),
                };
                loop {
                    let read = tokio::io::AsyncReadExt::read(&mut part, &mut buffer).await?;
                    if read == 0 {
                        break;
                    }
                    size += read as u64;
                    if size > max_bytes {
                        return Err(ApiError::TooLarge);
                    }
                    hasher.update(&buffer[..read]);
                    out.write_all(&buffer[..read]).await?;
                }
            }
            out.sync_all().await?;
            let hash = hex::encode(hasher.finalize());
            if hash != expected {
                return Err(ApiError::bad(
                    "the uploaded parts do not add up to the file with this hash",
                ));
            }
            Ok(Stored { hash, size })
        }
        .await;
        let stored = match result {
            Ok(stored) => stored,
            Err(error) => {
                let _ = tokio::fs::remove_file(&joined).await;
                return Err(error);
            }
        };
        let target = self.path(vault_id, &stored.hash);
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::rename(&joined, &target).await?;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(stored)
    }

    pub async fn abandon_upload(&self, vault_id: &str, upload_id: &str) {
        let _ = tokio::fs::remove_dir_all(self.upload_dir(vault_id, upload_id)).await;
    }

    /// Removes uploads in parts that were started longer ago than `max_age`
    /// and never finished. Returns how many.
    pub fn sweep_uploads(&self, max_age: std::time::Duration) -> std::io::Result<usize> {
        let list = |dir: &Path| match std::fs::read_dir(dir) {
            Ok(entries) => Ok(entries.filter_map(Result::ok).collect::<Vec<_>>()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        };
        let mut removed = 0;
        for vault in list(&self.root)? {
            for upload in list(&vault.path().join(UPLOADS_DIR))? {
                let age = upload
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|time| time.elapsed().ok());
                if age.is_some_and(|age| age > max_age) {
                    std::fs::remove_dir_all(upload.path())?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    pub async fn remove(&self, vault_id: &str, hash: &str) {
        let _ = tokio::fs::remove_file(self.path(vault_id, hash)).await;
    }

    /// Deletes everything stored for a vault.
    pub fn remove_vault(&self, vault_id: &str) -> std::io::Result<()> {
        match std::fs::remove_dir_all(self.vault_dir(vault_id)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}
