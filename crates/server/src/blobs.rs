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
