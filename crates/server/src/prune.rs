//! Thins out old versions and removes blobs nothing refers to.
//!
//! With live sync a note can get a new version every few seconds, and every
//! version is a full encrypted copy. So of the versions that are not current,
//! only these are kept:
//!
//! - versions a device may still need as the base of a merge: what was
//!   current when that device last pulled,
//! - one version per ten minutes for the last day, one per hour before that,
//!
//! and the second kind only until it has been out of date for longer than the
//! vault's history period.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, params};

use crate::api::AppState;
use crate::error::ApiResult;

const MINUTE: i64 = 60 * 1000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
/// A blob may be uploaded this long before the version that uses it is pushed.
const UPLOAD_GRACE: i64 = DAY;
/// Merge bases are kept for devices that pulled within the history period,
/// and at least this long.
const MIN_BASE_DAYS: i64 = 7;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub versions: usize,
    pub blobs: usize,
    /// Folders and links in the shares folder that belonged to no share.
    pub shares: usize,
}

#[derive(Debug, Clone, Copy)]
struct Version {
    version: i64,
    seq: i64,
    created_at: i64,
}

/// Which of a file's versions to delete. `versions` is ordered oldest first
/// and includes the current one. `acks` are the sequence numbers that devices
/// have pulled up to.
fn expendable(versions: &[Version], acks: &[i64], history: i64, now: i64) -> Vec<i64> {
    let Some((current, older)) = versions.split_last() else {
        return Vec::new();
    };
    let mut keep: HashSet<i64> = HashSet::from([current.version]);

    for ack in acks {
        // The newest version the device has seen.
        if let Some(base) = versions.iter().rev().find(|version| version.seq <= *ack) {
            keep.insert(base.version);
        }
    }

    // The last version of every time bucket, unless it went out of date too long ago.
    let mut last_in_bucket: HashMap<(bool, i64), &Version> = HashMap::new();
    for version in older {
        let recent = now - version.created_at < DAY;
        let width = if recent { 10 * MINUTE } else { HOUR };
        last_in_bucket.insert((recent, version.created_at.div_euclid(width)), version);
    }
    for version in last_in_bucket.values() {
        let replaced_at = versions
            .iter()
            .find(|next| next.version > version.version)
            .map_or(now, |next| next.created_at);
        if now - replaced_at <= history {
            keep.insert(version.version);
        }
    }

    older
        .iter()
        .map(|version| version.version)
        .filter(|version| !keep.contains(version))
        .collect()
}

/// Deletes the versions that are not kept. Returns how many.
pub fn prune_versions(conn: &mut Connection, now: i64) -> ApiResult<usize> {
    let vaults: Vec<(String, i64)> = {
        let mut statement = conn.prepare("SELECT id, history_days FROM vaults")?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };

    let mut removed = 0;
    for (vault_id, history_days) in vaults {
        let history = history_days * DAY;
        let acks: Vec<i64> = {
            let mut statement = conn.prepare(
                "SELECT dv.seq FROM device_vaults dv JOIN devices d ON d.id = dv.device_id
                 WHERE dv.vault_id = ?1 AND d.revoked_at IS NULL AND dv.updated_at >= ?2",
            )?;
            let since = now - history_days.max(MIN_BASE_DAYS) * DAY;
            statement
                .query_map(params![vault_id, since], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };

        // Only files that have more than their current version.
        let mut files: HashMap<String, Vec<Version>> = HashMap::new();
        {
            let mut statement = conn.prepare(
                "SELECT file_id, version, seq, created_at FROM versions
                 WHERE vault_id = ?1 AND file_id IN
                     (SELECT file_id FROM versions WHERE vault_id = ?1 GROUP BY file_id HAVING COUNT(*) > 1)
                 ORDER BY file_id, version",
            )?;
            let rows = statement.query_map([&vault_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Version {
                        version: row.get(1)?,
                        seq: row.get(2)?,
                        created_at: row.get(3)?,
                    },
                ))
            })?;
            for row in rows {
                let (file_id, version) = row?;
                files.entry(file_id).or_default().push(version);
            }
        }

        let tx = conn.transaction()?;
        {
            let mut delete =
                tx.prepare("DELETE FROM versions WHERE vault_id = ?1 AND file_id = ?2 AND version = ?3")?;
            for (file_id, versions) in &files {
                for version in expendable(versions, &acks, history, now) {
                    removed += delete.execute(params![vault_id, file_id, version])?;
                }
            }
        }
        tx.commit()?;
    }
    Ok(removed)
}

/// Removes blobs that no kept version refers to. Runs with the database
/// locked, so an upload cannot slip in between the check and the delete.
pub fn prune_blobs(conn: &mut Connection, state: &AppState, now: i64) -> ApiResult<usize> {
    let orphans: Vec<(String, String)> = {
        let mut statement = conn.prepare(
            "SELECT b.vault_id, b.hash FROM blobs b
             WHERE b.created_at < ?1
               AND NOT EXISTS (SELECT 1 FROM versions v WHERE v.vault_id = b.vault_id AND v.blob = b.hash)",
        )?;
        statement
            .query_map([now - UPLOAD_GRACE], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (vault_id, hash) in &orphans {
        conn.execute("DELETE FROM blobs WHERE vault_id = ?1 AND hash = ?2", [vault_id, hash])?;
        match std::fs::remove_file(state.blobs.path(vault_id, hash)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(vault = %vault_id, blob = %hash, "could not remove blob: {error}");
            }
            _ => {}
        }
    }
    Ok(orphans.len())
}

pub async fn run(state: &AppState, now: i64) -> ApiResult<Report> {
    let worker = state.clone();
    state
        .db
        .run(move |conn| {
            let versions = prune_versions(conn, now)?;
            let blobs = prune_blobs(conn, &worker, now)?;
            // Still holding the database, so no share is created in between.
            let shares = worker.shares.sweep(&crate::store::all_shares(conn)?)?;
            let abandoned = worker
                .blobs
                .sweep_uploads(std::time::Duration::from_millis(UPLOAD_GRACE as u64))?;
            if abandoned > 0 {
                tracing::info!("removed {abandoned} uploads that were never finished");
            }
            Ok(Report {
                versions,
                blobs,
                shares,
            })
        })
        .await
}

/// Prunes shortly after start and then every hour.
pub async fn run_forever(state: AppState) {
    let mut timer = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    loop {
        timer.tick().await;
        match run(&state, crate::util::now_ms()).await {
            Ok(report) if report != Report::default() => {
                tracing::info!(
                    "pruned {} old versions, {} unused blobs and {} leftover share files",
                    report.versions,
                    report.blobs,
                    report.shares
                );
            }
            Ok(_) => {}
            Err(error) => tracing::error!("pruning failed: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(version: i64, created_at: i64) -> Version {
        Version {
            version,
            seq: version,
            created_at,
        }
    }

    const NOW: i64 = 100 * DAY;
    const MONTH: i64 = 30 * DAY;

    #[test]
    fn the_current_version_always_stays() {
        assert!(expendable(&[version(1, 0)], &[], 0, NOW).is_empty());
        assert!(expendable(&[], &[], MONTH, NOW).is_empty());
    }

    #[test]
    fn a_burst_of_saves_keeps_its_last_version() {
        // Five saves within two minutes, an hour ago, then the current one.
        let start = NOW - HOUR - (NOW - HOUR) % (10 * MINUTE);
        let mut versions: Vec<Version> = (1..=5).map(|n| version(n, start + n * 20_000)).collect();
        versions.push(version(6, NOW - MINUTE));
        assert_eq!(expendable(&versions, &[], MONTH, NOW), [1, 2, 3, 4]);
    }

    #[test]
    fn older_than_a_day_keeps_one_version_per_hour() {
        let start = NOW - 3 * DAY - (NOW - 3 * DAY) % HOUR;
        let versions = [
            version(1, start + 5 * MINUTE),
            version(2, start + 25 * MINUTE),
            version(3, start + 55 * MINUTE),
            version(4, start + HOUR + MINUTE),
            version(5, NOW),
        ];
        assert_eq!(expendable(&versions, &[], MONTH, NOW), [1, 2]);
    }

    #[test]
    fn versions_out_of_date_for_longer_than_the_history_period_go() {
        // Version 1 was replaced 40 days ago, version 2 only yesterday.
        let versions = [
            version(1, NOW - 50 * DAY),
            version(2, NOW - 40 * DAY),
            version(3, NOW - DAY),
        ];
        assert_eq!(expendable(&versions, &[], MONTH, NOW), [1]);
        // With no history at all only the current version is left.
        assert_eq!(expendable(&versions, &[], 0, NOW), [1, 2]);
    }

    #[test]
    fn the_version_a_device_last_saw_is_kept_as_its_merge_base() {
        let start = NOW - HOUR - (NOW - HOUR) % (10 * MINUTE);
        let mut versions: Vec<Version> = (1..=5).map(|n| version(n, start + n * 20_000)).collect();
        versions.push(version(6, NOW - MINUTE));
        // A device pulled when version 2 was current, another has everything.
        assert_eq!(expendable(&versions, &[2, 6], MONTH, NOW), [1, 3, 4]);
        // The base is kept even when there is no history.
        assert_eq!(expendable(&versions, &[2], 0, NOW), [1, 3, 4, 5]);
        // A device that pulled before the file existed pins nothing.
        assert_eq!(expendable(&versions, &[0], 0, NOW), [1, 2, 3, 4, 5]);
    }
}
