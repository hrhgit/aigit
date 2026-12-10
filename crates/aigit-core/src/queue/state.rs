//! Single place for queue entry terminal transitions.
//!
//! Active entries have `outcome IS NULL`; their read-time `state` (`queued` or
//! `waiting`) is derived from `verdicts`. Every transition to an ended outcome
//! (`landed`, `rejected`, `noop`, `canceled`) goes through this module so
//! `outcome`, `reason`, `detail`, `ended`, `candidate`, and `main_at` stay
//! consistent.
use crate::error::Result;
use crate::store::{now, one};
use rusqlite::{Connection, params};
use serde_json::Value;

/// Every read-time state of an entry that has not ended.
pub const IN_LINE: &[&str] = &["queued", "waiting"];

/// Whether read-time `state` is still active (`queued` or `waiting`).
pub fn is_in_line(state: &str) -> bool {
    IN_LINE.contains(&state)
}

/// Terminal transition payload for ending an active queue entry (`rejected`,
/// `noop`, or `canceled`).
pub(crate) struct End<'a> {
    pub outcome: &'static str,
    pub reason: &'a str,
    pub detail: &'a Value,
    pub main_at: Option<&'a str>,
    pub clear_candidate: bool,
}

/// Inside a write transaction: move active entry `id` to a non-landing outcome
/// (`rejected`, `noop`, or `canceled`). Returns `true` if the entry was active
/// and moved.
pub(crate) fn end_entry_in(db: &Connection, id: i64, end: End<'_>) -> Result<bool> {
    let detail = end.detail.to_string();
    let ts = now();
    let moved = if end.clear_candidate {
        db.execute(
            "UPDATE queue
             SET outcome=?2, reason=?3, detail=?4, candidate=NULL, main_at=?5, ended=?6
             WHERE id=?1 AND outcome IS NULL",
            params![id, end.outcome, end.reason, detail, end.main_at, ts],
        )?
    } else if let Some(main_at) = end.main_at {
        db.execute(
            "UPDATE queue
             SET outcome=?2, reason=?3, detail=?4, main_at=?5, ended=?6
             WHERE id=?1 AND outcome IS NULL",
            params![id, end.outcome, end.reason, detail, main_at, ts],
        )?
    } else {
        db.execute(
            "UPDATE queue
             SET outcome=?2, reason=?3, detail=?4, ended=?5
             WHERE id=?1 AND outcome IS NULL",
            params![id, end.outcome, end.reason, detail, ts],
        )?
    };
    Ok(moved > 0)
}

/// Inside a write transaction: settle entry `id` as `landed` at `landed_commit`
/// (whose parent on main is `prev_main`).
///
/// If `only_active` is `true`, only active (`outcome IS NULL`) entries move;
/// if `false` (matched by `candidate = landed_commit`), any non-landed row is
/// reconciled to `landed`. Any stale candidate commit different from
/// `landed_commit` has its verdicts deleted; verdicts on `landed_commit` itself
/// are preserved because it is now a commit on main.
pub(crate) fn settle_landed_in(
    db: &Connection,
    id: i64,
    landed_commit: &str,
    prev_main: Option<&str>,
    only_active: bool,
) -> Result<bool> {
    let old_cand: Option<String> = one(db, "SELECT candidate FROM queue WHERE id=?1", [id])?;
    let sql = if only_active {
        "UPDATE queue
         SET outcome='landed', reason='', detail='null',
             candidate=?2, main_at=COALESCE(?3, main_at), ended=?4
         WHERE id=?1 AND outcome IS NULL"
    } else {
        "UPDATE queue
         SET outcome='landed', reason='', detail='null',
             candidate=?2, main_at=COALESCE(?3, main_at), ended=?4
         WHERE id=?1 AND (outcome IS NULL OR outcome<>'landed')"
    };
    let moved = db.execute(sql, params![id, landed_commit, prev_main, now()])? > 0;
    if moved
        && let Some(old) = old_cand.as_deref()
        && old != landed_commit
    {
        super::verdicts::delete_for_commit(db, old)?;
    }
    Ok(moved)
}
