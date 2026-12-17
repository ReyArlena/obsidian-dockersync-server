//! Decrypts a vault to a plain folder, without Obsidian or the plugin.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use dockersync_format::{Envelope, decrypt_blob, decrypt_meta, parse_id, unwrap_key};
use rusqlite::OptionalExtension;

use crate::blobs::BlobStore;
use crate::db::Db;
use crate::store;

#[derive(Debug, Default)]
pub struct Report {
    pub written: usize,
    pub failed: Vec<String>,
}

/// The vault of a user by id or by label.
pub fn find_vault(db: &Db, user: &str, vault: &str) -> Result<String, String> {
    let user = user.trim().to_lowercase();
    let vault = vault.trim().to_owned();
    db.run_blocking(|conn| {
        let Some(user) = store::find_user(conn, &user)? else {
            return Ok(Err(format!("no user named {user}")));
        };
        let vaults = store::list_vaults(conn, user.id)?;
        let matches: Vec<_> = vaults
            .iter()
            .filter(|v| v.id == vault || v.label.eq_ignore_ascii_case(&vault))
            .collect();
        Ok(match matches.as_slice() {
            [one] => Ok(one.id.clone()),
            [] => {
                let known: Vec<String> = vaults.iter().map(|v| format!("{} ({})", v.label, v.id)).collect();
                Err(format!(
                    "{} has no vault named {vault}. Vaults: {}",
                    user.name,
                    known.join(", ")
                ))
            }
            _ => Err(format!(
                "{} has several vaults named {vault}, use the id instead",
                user.name
            )),
        })
    })
    .map_err(|e| e.to_string())?
}

/// A path from decrypted metadata, made safe to join onto the output folder.
fn safe_relative(path: &str) -> Option<PathBuf> {
    let candidate = Path::new(path);
    let mut safe = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => safe.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if safe.as_os_str().is_empty() { None } else { Some(safe) }
}

pub fn export(db: &Db, blobs: &BlobStore, vault_id: &str, passphrase: &str, out: &Path) -> Result<Report, String> {
    let envelope: Option<String> = db
        .run_blocking(|conn| {
            Ok(conn
                .query_row("SELECT envelope FROM vaults WHERE id = ?1", [vault_id], |row| {
                    row.get(0)
                })
                .optional()?)
        })
        .map_err(|e| e.to_string())?;
    let envelope: Envelope =
        serde_json::from_str(&envelope.ok_or("vault not found")?).map_err(|e| format!("stored envelope: {e}"))?;
    let id = parse_id(vault_id).map_err(|e| e.to_string())?;
    let vault_key = unwrap_key(&envelope, passphrase, &id).map_err(|_| "wrong passphrase".to_owned())?;
    let keys = vault_key.sub_keys();

    let files = db
        .run_blocking(|conn| store::list_live(conn, vault_id))
        .map_err(|e| e.to_string())?;
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;

    let mut report = Report::default();
    for record in files {
        let result = (|| -> Result<PathBuf, String> {
            let file_id = parse_id(&record.id).map_err(|e| e.to_string())?;
            let meta = decrypt_meta(&keys.meta, &file_id, &record.meta).map_err(|e| format!("metadata: {e}"))?;
            let relative = safe_relative(&meta.path).ok_or_else(|| format!("unsafe path {:?}", meta.path))?;
            let hash = record.blob.as_deref().ok_or("no content")?;
            let sealed = std::fs::read(blobs.path(vault_id, hash)).map_err(|e| format!("{}: blob: {e}", meta.path))?;
            let plain =
                decrypt_blob(&keys.file_key(&file_id), &file_id, &sealed).map_err(|e| format!("{}: {e}", meta.path))?;

            let target = out.join(&relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", meta.path))?;
            }
            std::fs::write(&target, plain).map_err(|e| format!("{}: {e}", meta.path))?;
            if let Ok(millis) = u64::try_from(meta.mtime) {
                let file = std::fs::File::options()
                    .write(true)
                    .open(&target)
                    .map_err(|e| e.to_string())?;
                let _ = file.set_modified(UNIX_EPOCH + Duration::from_millis(millis));
            }
            Ok(relative)
        })();
        match result {
            Ok(_) => report.written += 1,
            Err(reason) => report.failed.push(format!("file {}: {reason}", record.id)),
        }
    }
    Ok(report)
}
