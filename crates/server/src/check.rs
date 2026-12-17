//! Verifies what is stored: every blob is on disk and matches its hash, and
//! every kept version has its blob.

use std::io::Read;

use sha2::{Digest, Sha256};

use crate::blobs::BlobStore;
use crate::db::Db;

#[derive(Debug, Default)]
pub struct Report {
    pub blobs: usize,
    pub problems: Vec<String>,
}

fn hash_file(path: &std::path::Path) -> std::io::Result<(String, u64)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

pub fn check(db: &Db, blobs: &BlobStore) -> Result<Report, String> {
    // (vault, blob hash, size) and (vault, file, version).
    type Rows = Vec<(String, String, i64)>;
    let (stored, missing): (Rows, Rows) = db
        .run_blocking(|conn| {
            let mut statement = conn.prepare("SELECT vault_id, hash, size FROM blobs ORDER BY vault_id, hash")?;
            let stored = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut statement = conn.prepare(
                "SELECT v.vault_id, v.file_id, v.version FROM versions v
                 WHERE v.blob IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM blobs b WHERE b.vault_id = v.vault_id AND b.hash = v.blob)",
            )?;
            let missing = statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok((stored, missing))
        })
        .map_err(|e| e.to_string())?;

    let mut report = Report {
        blobs: stored.len(),
        ..Report::default()
    };
    for (vault, file, version) in missing {
        report
            .problems
            .push(format!("vault {vault}: version {version} of file {file} has no blob"));
    }
    for (vault, hash, size) in stored {
        match hash_file(&blobs.path(&vault, &hash)) {
            Err(error) => report.problems.push(format!("vault {vault}: blob {hash}: {error}")),
            Ok((found, _)) if found != hash => report.problems.push(format!("vault {vault}: blob {hash} is damaged")),
            Ok((_, found)) if found != size as u64 => {
                report
                    .problems
                    .push(format!("vault {vault}: blob {hash} has the wrong size"));
            }
            Ok(_) => {}
        }
    }
    Ok(report)
}
