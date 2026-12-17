//! Writes the files of the share site. Used by the sync API only.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

use super::{ASSETS_DIR, LINKS_DIR, META_FILE, Meta, PAGE_FILE, shares_dir, valid_asset_name, valid_share_id};
use crate::error::{ApiError, ApiResult};
use crate::util::new_secret;

/// A folder that was only just made may belong to a share that is being created.
const SWEEP_GRACE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

#[derive(Debug, Clone)]
pub struct ShareStore {
    root: PathBuf,
    /// One change to the files at a time, so a page and its details always belong together.
    writing: Arc<tokio::sync::Mutex<()>>,
}

async fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Writes a file so that readers see the old content or the new, never half of it.
async fn replace(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(new_secret("tmp-"));
    tokio::fs::write(&tmp, content).await?;
    tokio::fs::rename(&tmp, path).await
}

impl ShareStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: shares_dir(data_dir),
            writing: Arc::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Makes the folder of a new share and the link that leads to it.
    pub async fn create(&self, id: &str, link: &str) -> std::io::Result<()> {
        let _guard = self.writing.lock().await;
        tokio::fs::create_dir_all(self.root.join(id).join(ASSETS_DIR)).await?;
        tokio::fs::create_dir_all(self.root.join(LINKS_DIR)).await?;
        replace(&self.root.join(LINKS_DIR).join(link), id.as_bytes()).await
    }

    /// The embedded files a share has, by name.
    pub async fn assets(&self, id: &str) -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        let mut entries = match tokio::fs::read_dir(self.root.join(id).join(ASSETS_DIR)).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
            Err(error) => return Err(error),
        };
        while let Some(entry) = entries.next_entry().await? {
            if let Some(name) = entry.file_name().to_str().filter(|name| valid_asset_name(name)) {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Streams an embedded file to disk. The name must already be checked.
    pub async fn put_asset(&self, id: &str, name: &str, body: Body, max_bytes: u64) -> ApiResult<u64> {
        let dir = self.root.join(id).join(ASSETS_DIR);
        tokio::fs::create_dir_all(&dir).await?;
        let tmp = dir.join(new_secret(".upload-"));
        let written = async {
            let mut file = tokio::fs::File::create(&tmp).await?;
            let mut size: u64 = 0;
            let mut stream = body.into_data_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| ApiError::bad(format!("upload was interrupted: {e}")))?;
                size += chunk.len() as u64;
                if size > max_bytes {
                    return Err(ApiError::TooLarge);
                }
                file.write_all(&chunk).await?;
            }
            file.sync_all().await?;
            Ok(size)
        }
        .await;
        match written {
            Ok(size) => {
                tokio::fs::rename(&tmp, dir.join(name)).await?;
                Ok(size)
            }
            Err(error) => {
                let _ = tokio::fs::remove_file(&tmp).await;
                Err(error)
            }
        }
    }

    /// Publishes a page: the fragment, its details, and the embedded files it
    /// uses. Every other embedded file of the share is removed. Fails without
    /// changing the page if one it uses was not uploaded.
    pub async fn publish(&self, id: &str, meta: &Meta, fragment: &str, assets: &[String]) -> ApiResult<()> {
        let _guard = self.writing.lock().await;
        let dir = self.root.join(id);
        let present = self.assets(id).await?;
        let missing: Vec<&str> = assets
            .iter()
            .filter(|name| !present.contains(name))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(ApiError::bad(format!(
                "these files were not uploaded: {}",
                missing.join(", ")
            )));
        }
        tokio::fs::create_dir_all(&dir).await?;
        replace(&dir.join(PAGE_FILE), fragment.as_bytes()).await?;
        let details = serde_json::to_vec(meta).map_err(|e| ApiError::Internal(e.to_string()))?;
        replace(&dir.join(META_FILE), &details).await?;
        for name in present.iter().filter(|name| !assets.contains(name)) {
            remove_if_there(&dir.join(ASSETS_DIR).join(name)).await?;
        }
        Ok(())
    }

    /// Takes a share off the site.
    pub async fn remove(&self, id: &str, link: &str) -> std::io::Result<()> {
        let _guard = self.writing.lock().await;
        remove_if_there(&self.root.join(LINKS_DIR).join(link)).await?;
        match tokio::fs::remove_dir_all(self.root.join(id)).await {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// The same, for the command line.
    pub fn remove_blocking(&self, id: &str, link: &str) -> std::io::Result<()> {
        let gone = |result: std::io::Result<()>| match result {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
        gone(std::fs::remove_file(self.root.join(LINKS_DIR).join(link)))?;
        gone(std::fs::remove_dir_all(self.root.join(id)))
    }

    /// Removes folders and links of shares the database does not know, left
    /// behind when the server stopped in the middle of a change. `known`
    /// holds the share id and link of every share. Returns how many were removed.
    pub fn sweep(&self, known: &[(String, String)]) -> std::io::Result<usize> {
        let ids: HashSet<&str> = known.iter().map(|(id, _)| id.as_str()).collect();
        let links: HashSet<&str> = known.iter().map(|(_, link)| link.as_str()).collect();
        let old = |entry: &std::fs::DirEntry| {
            entry
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|time| time.elapsed().ok())
                .is_some_and(|age| age > SWEEP_GRACE)
        };
        let entries = |dir: &Path| match std::fs::read_dir(dir) {
            Ok(entries) => Ok(entries.filter_map(Result::ok).collect::<Vec<_>>()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        };

        let mut removed = 0;
        for entry in entries(&self.root)? {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if valid_share_id(name) && !ids.contains(name) && old(&entry) {
                std::fs::remove_dir_all(entry.path())?;
                removed += 1;
            }
        }
        for entry in entries(&self.root.join(LINKS_DIR))? {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !links.contains(name) && old(&entry) {
                std::fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}
