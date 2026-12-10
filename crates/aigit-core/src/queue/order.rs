//! Order of a change's versions in the queue (`docs/plan-queue.md`):
//! a change has at most one active `land` entry; versions older than an active
//! entry or a live (unreverted) landing are rejected (`replaced`); a version
//! that already has a live landing is not re-enqueued.
use crate::error::{Error, Result};
use crate::store::{one, row};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// A newer version of `change` than `seq`: in an active `land` entry other than
/// `but`, or in a live (unreverted) landing.
pub(crate) fn newer_than(
    db: &Connection,
    change: &str,
    but: Option<i64>,
    seq: i64,
) -> Result<Option<Value>> {
    let sql = "SELECT q.id, q.version FROM queue q JOIN versions v ON v.commit_sha=q.version
               WHERE q.change_id=?1 AND q.id<>?2 AND v.seq>?3
                 AND q.outcome IS NULL AND q.kind='land'
               ORDER BY q.id DESC LIMIT 1";
    let but = but.unwrap_or(0);
    if let Some((by, version)) = row::<(i64, String)>(db, sql, params![change, but, seq])? {
        return Ok(Some(json!({"by": by, "version": version})));
    }
    let sql = concat!(
        "SELECT l.main_commit, l.version FROM landings l JOIN versions v ON v.commit_sha=l.version
         WHERE l.change_id=?1 AND v.seq>?2 AND ",
        crate::store::live_landing!(),
        " ORDER BY v.seq DESC LIMIT 1"
    );
    let landed = row::<(String, String)>(db, sql, params![change, seq])?;
    Ok(landed.map(|(main, version)| json!({"landed": main, "version": version})))
}

/// Whether `(change, version)` currently has a live (unreverted) landing on
/// main; if so, returns `(main_commit, created)`.
pub(crate) fn live_landing_of(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<(String, i64)>> {
    let sql = concat!(
        "SELECT l.main_commit, l.created FROM landings l
         WHERE l.change_id=?1 AND l.version=?2 AND ",
        crate::store::live_landing!(),
        " ORDER BY l.rowid DESC LIMIT 1"
    );
    row(db, sql, [change, version])
}

/// Latest `queue` entry id that landed `(change, version)`, if any.
pub(crate) fn landed_entry_id(db: &Connection, change: &str, version: &str) -> Result<Option<i64>> {
    one(
        db,
        "SELECT id FROM queue
         WHERE change_id=?1 AND version=?2 AND kind='land' AND outcome='landed'
         ORDER BY id DESC LIMIT 1",
        [change, version],
    )
}

/// Error returned when a request asks to land a version older than `newer`.
pub(crate) fn older(newer: Value) -> Error {
    let short = |v: &Value| {
        v.as_str()
            .unwrap_or("")
            .chars()
            .take(12)
            .collect::<String>()
    };
    let version = short(&newer["version"]);
    let text = match newer["by"].as_i64() {
        Some(by) => format!("这个改动更新的一版 {version} 已经在排（第 {by} 号），旧的一版不排"),
        None => format!("这个改动更新的一版 {version} 已经落地了，旧的一版不排"),
    };
    Error::new(
        "replaced",
        format!("{text}；要落旧的内容，请把它发成新的一版"),
    )
    .with(newer)
}
