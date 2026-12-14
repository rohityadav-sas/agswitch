use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;

use crate::model::QuotaData;
use crate::util;

#[derive(Clone, Debug)]
pub struct SnapshotRow {
    pub ts: i64,
    pub account: String,
    pub group: String,
    pub bucket: String,
    pub remaining: f64,
    pub reset_time: Option<String>,
}

pub fn open() -> Result<Connection> {
    util::ensure_layout()?;
    let path = util::history_path();
    let conn = Connection::open(&path).with_context(|| format!("opening {}", path.display()))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS snapshots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            account TEXT NOT NULL,
            group_name TEXT NOT NULL,
            bucket_id TEXT NOT NULL,
            bucket_name TEXT NOT NULL,
            window TEXT,
            remaining REAL NOT NULL,
            reset_time TEXT,
            source TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_snapshots_account_ts
            ON snapshots(account, ts);
        CREATE INDEX IF NOT EXISTS idx_snapshots_bucket_ts
            ON snapshots(bucket_id, ts);
        CREATE TABLE IF NOT EXISTS events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ts INTEGER NOT NULL,
            account TEXT,
            kind TEXT NOT NULL,
            detail TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts);",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(conn)
}

pub fn record_quota(account: &str, quota: &QuotaData, source: &str) -> Result<()> {
    if quota.is_empty() {
        return Ok(());
    }
    let conn = open()?;
    let now = util::now_ts();
    for group in &quota.groups {
        for bucket in &group.buckets {
            let last: Option<(i64, f64, Option<String>)> = conn
                .query_row(
                    "SELECT ts, remaining, reset_time FROM snapshots
                     WHERE account = ?1 AND bucket_id = ?2
                     ORDER BY ts DESC LIMIT 1",
                    params![account, bucket.id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            if let Some((last_ts, last_remaining, last_reset)) = last
                && now - last_ts < 300
                && (last_remaining - bucket.remaining).abs() < 0.005
                && last_reset == bucket.reset_time
            {
                continue;
            }
            conn.execute(
                "INSERT INTO snapshots
                 (ts, account, group_name, bucket_id, bucket_name, window, remaining, reset_time, source)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    now,
                    account,
                    group.name,
                    bucket.id,
                    bucket.name,
                    bucket.window,
                    bucket.remaining,
                    bucket.reset_time,
                    source
                ],
            )?;
        }
    }
    Ok(())
}

pub fn record_event(account: Option<&str>, kind: &str, detail: Option<&str>) -> Result<()> {
    let conn = open()?;
    conn.execute(
        "INSERT INTO events (ts, account, kind, detail) VALUES (?1, ?2, ?3, ?4)",
        params![util::now_ts(), account, kind, detail],
    )?;
    Ok(())
}

pub fn recent(account: Option<&str>, since_ts: i64, limit: usize) -> Result<Vec<SnapshotRow>> {
    let conn = open()?;
    let mut stmt = conn.prepare(
        "SELECT ts, account, group_name, bucket_name, remaining, reset_time
         FROM snapshots
         WHERE ts >= ?1 AND (?2 IS NULL OR account = ?2)
         ORDER BY ts DESC LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![since_ts, account, limit as i64], |row| {
            Ok(SnapshotRow {
                ts: row.get(0)?,
                account: row.get(1)?,
                group: row.get(2)?,
                bucket: row.get(3)?,
                remaining: row.get(4)?,
                reset_time: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn since_from_duration(duration: std::time::Duration) -> i64 {
    util::now_ts() - duration.as_secs() as i64
}
