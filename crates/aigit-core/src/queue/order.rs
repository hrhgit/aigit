//! The order of a change's versions in the queue (`docs/core/merge.md`,
//! "排队和落地"). One rule: versions of a change land in the order they were
//! published, and a change has one request in line to land, besides one
//! that is being asked about or landing, which may have a newer one behind
//! it.
//!
//! It holds at the three points where it could break: a request comes for
//! a version older than one in line or landed (refused, `older`); a request
//! being asked about or landing comes back in line while a newer one waits
//! behind it (it ends there, replaced: `back_in_line`); the runner takes up
//! a request whose change had a newer version land meanwhile, from main's
//! history (`newer_than`, in `candidate.rs`).
use super::state::{To, shift};
use super::{IN_LINE, listed};
use crate::error::{Error, Result};
use crate::store::{event, row};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// A newer version of `change` than its version number `seq`: in line to
/// land in another request than `but`, or landed and not taken back. What
/// a request for the older one is replaced by: `{"by", "version"}` for the
/// request, `{"landed", "version"}` for the landing.
pub(crate) fn newer_than(
    db: &Connection,
    change: &str,
    but: Option<i64>,
    seq: i64,
) -> Result<Option<Value>> {
    let sql = format!(
        "SELECT q.id, q.version FROM queue q JOIN versions v ON v.commit_sha=q.version
         WHERE q.change_id=?1 AND q.id<>?2 AND v.seq>?3 AND q.state IN {}
         AND q.id NOT IN (SELECT entry FROM reverts) ORDER BY q.id DESC LIMIT 1",
        listed(IN_LINE)
    );
    let but = but.unwrap_or(0);
    if let Some((by, version)) = row::<(i64, String)>(db, &sql, params![change, but, seq])? {
        return Ok(Some(json!({"by": by, "version": version})));
    }
    let sql =
        "SELECT l.main_commit, l.version FROM landings l JOIN versions v ON v.commit_sha=l.version
               WHERE l.change_id=?1 AND v.seq>?2
               AND l.main_commit NOT IN (SELECT landing FROM reverted) ORDER BY v.seq DESC LIMIT 1";
    let landed = row::<(String, String)>(db, sql, params![change, seq])?;
    Ok(landed.map(|(main, version)| json!({"landed": main, "version": version})))
}

/// The answer to a request for a version older than `newer` (`newer_than`):
/// it is not put in line. To land older content, publish it again as a
/// new version.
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

/// Inside a write: entry `id`, which was being asked about or landing (in
/// one of `from`), goes back in line as `to` (queued, or waiting) — unless
/// by now a newer version of its change is in line or landed. Then it ends
/// there, `canceled` with reason `replaced`, and says so. Returns whether
/// it went back in line.
pub(crate) fn back_in_line(db: &Connection, id: i64, from: &[&str], to: To) -> Result<bool> {
    let sql = "SELECT q.change_id, q.version, v.seq FROM queue q
               JOIN versions v ON v.commit_sha=q.version
               WHERE q.id=?1 AND q.id NOT IN (SELECT entry FROM reverts)";
    let found: Option<(String, String, i64)> = db
        .prepare_cached(sql)?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let newer = match &found {
        Some((change, _, seq)) => newer_than(db, change, Some(id), *seq)?,
        None => None, // a revert or a rollback: about no one version
    };
    let (Some(detail), Some((change, version, _))) = (newer, found) else {
        return shift(db, id, from, to);
    };
    let ended = To::Ended {
        state: "canceled",
        reason: "replaced",
        detail: &detail,
    };
    if shift(db, id, from, ended)? {
        let data = json!({"entry": id, "version": version, "reason": "replaced", "detail": detail});
        event(db, "canceled", Some(&change), data)?;
    }
    Ok(false)
}
