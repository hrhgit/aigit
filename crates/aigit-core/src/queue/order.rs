//! Order of a change's versions in the queue (`docs/core/merge.md`):
//! a change has at most one active `land` entry; versions older than an active
//! entry or a live (unreverted) landing are rejected (`replaced`); a version
//! that already has a live landing is not re-enqueued.
use crate::error::{Error, Result};
use crate::store::Connection;
use crate::store::landings;
#[cfg(not(feature = "native-store"))]
use crate::store::{one, row};
#[cfg(not(feature = "native-store"))]
use rusqlite::params;
use serde_json::{Value, json};

/// A newer version of `change` than `seq`: in an active `land` entry other than
/// `but`, or in a live (unreverted) landing.
pub(crate) fn newer_than(
    db: &Connection,
    change: &str,
    but: Option<i64>,
    seq: i64,
) -> Result<Option<Value>> {
    #[cfg(feature = "native-store")]
    {
        if let Some((by, version)) = crate::queue::native::newer(db, change, but, seq)? {
            return Ok(Some(json!({"by": by, "version": version})));
        }
        let landed = landings::newer_live_landing(db, change, seq)?;
        return Ok(landed.map(|(main, version)| json!({"landed": main, "version": version})));
    }
    #[cfg(not(feature = "native-store"))]
    {
        let sql = "SELECT q.id, q.version FROM queue q JOIN versions v ON v.commit_sha=q.version
               WHERE q.change_id=?1 AND q.id<>?2 AND v.seq>?3
                 AND q.outcome IS NULL AND q.kind='land'
               ORDER BY q.id DESC LIMIT 1";
        let but = but.unwrap_or(0);
        if let Some((by, version)) = row::<(i64, String)>(db, sql, params![change, but, seq])? {
            return Ok(Some(json!({"by": by, "version": version})));
        }
        let landed = landings::newer_live_landing(db, change, seq)?;
        Ok(landed.map(|(main, version)| json!({"landed": main, "version": version})))
    }
}

/// Whether `(change, version)` currently has a live (unreverted) landing on
/// main; if so, returns `(main_commit, created)`.
pub(crate) fn live_landing_of(
    db: &Connection,
    change: &str,
    version: &str,
) -> Result<Option<(String, i64)>> {
    landings::latest_known_live_for_version(db, change, version)
}

/// The `queue` entry whose landing is `main_commit`, if a queue entry made it
/// (an entry settled by an earlier, since reverted landing does not count).
pub(crate) fn landed_entry_id(
    db: &Connection,
    change: &str,
    main_commit: &str,
) -> Result<Option<i64>> {
    #[cfg(feature = "native-store")]
    {
        return crate::queue::native::landed_entry_id(db, change, main_commit);
    }
    #[cfg(not(feature = "native-store"))]
    {
        one(
            db,
            "SELECT id FROM queue
         WHERE change_id=?1 AND candidate=?2 AND kind='land' AND outcome='landed'
         ORDER BY id DESC LIMIT 1",
            [change, main_commit],
        )
    }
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
