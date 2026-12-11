//! Single place for queue entry terminal transitions and outcome/reason catalog.
//!
//! Active entries have `outcome IS NULL`; their read-time `state` (`queued` or
//! `waiting`) is derived from `verdicts`. Every transition to an ended outcome
//! (`landed`, `rejected`, `noop`, `canceled`) goes through this module so
//! `outcome`, `reason`, `detail`, `ended`, `candidate`, `main_at`, verdicts,
//! `refs/aigit/cand/<id>`, and events stay consistent.
use super::{delete_cand_ref, verdicts};
use crate::error::Result;
use crate::store::{Store, column, event, now, one, row};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Every valid `(outcome, reason)` pair the kernel writes (the format-1
/// upgrade checks old rows against it, `store/upgrade/inspect.rs`).
pub(crate) const KNOWN_OUTCOME_REASONS: &[(&str, &str)] = &[
    ("landed", ""),
    ("rejected", "hook"),
    ("rejected", "conflict"),
    ("rejected", "missing"),
    ("rejected", "error"),
    ("canceled", "canceled"),
    ("canceled", "replaced"),
    ("canceled", "closed"),
    ("noop", "empty"),
];

pub(crate) fn is_known_outcome_reason(outcome: &str, reason: &str) -> bool {
    KNOWN_OUTCOME_REASONS.contains(&(outcome, reason))
}

/// Terminal transition payload for ending an active queue entry (`rejected`,
/// `noop`, or `canceled`). Always clears `queue.candidate`, deletes verdicts on
/// that candidate, and emits the corresponding outcome event.
pub(crate) struct End<'a> {
    pub outcome: &'static str,
    pub reason: &'a str,
    pub detail: &'a Value,
    pub main_at: Option<&'a str>,
}

/// Inside a write transaction: move active entry `id` to a non-landing outcome
/// (`rejected`, `noop`, or `canceled`), clear its `candidate` column and any
/// candidate verdicts, and emit the outcome event (`entry`, `kind`, `version`,
/// `reason`, plus `detail` when non-null). Returns `true` if the entry was
/// active and moved.
pub(crate) fn end_entry_in(db: &Connection, id: i64, end: End<'_>) -> Result<bool> {
    debug_assert!(
        is_known_outcome_reason(end.outcome, end.reason),
        "unknown (outcome, reason): ({}, {})",
        end.outcome,
        end.reason
    );
    let Some((kind, change_id, version, old_cand)) = row::<(String, String, String, Option<String>)>(
        db,
        "SELECT kind, change_id, version, candidate FROM queue WHERE id=?1 AND outcome IS NULL",
        [id],
    )?
    else {
        return Ok(false);
    };
    if let Some(old) = old_cand.as_deref() {
        verdicts::delete_for_commit(db, old)?;
    }
    let detail_text = end.detail.to_string();
    let moved = db.execute(
        "UPDATE queue
         SET outcome=?2, reason=?3, detail=?4, candidate=NULL,
             main_at=COALESCE(?5, main_at), ended=?6
         WHERE id=?1 AND outcome IS NULL",
        params![id, end.outcome, end.reason, detail_text, end.main_at, now()],
    )?;
    if moved == 0 {
        return Ok(false);
    }
    let mut data = json!({
        "entry": id,
        "kind": kind,
        "version": version,
        "reason": end.reason,
    });
    if !end.detail.is_null() {
        data["detail"] = end.detail.clone();
    }
    let said_of = (!change_id.is_empty()).then_some(change_id.as_str());
    event(db, end.outcome, said_of, data)?;
    Ok(true)
}

/// End active entry `id` atomically and drop its `refs/aigit/cand/<id>` ref.
pub(crate) fn end_entry(store: &Store, id: i64, end: End<'_>) -> Result<bool> {
    let moved = store.write(|db| end_entry_in(db, id, end))?;
    if moved {
        delete_cand_ref(store, id);
    }
    Ok(moved)
}

/// Which active peer entries ask for the same landing/revert/rollback on main.
pub(crate) enum LandMatch<'a> {
    Land { change: &'a str, version: &'a str },
    Revert { landing: &'a str },
    Rollback { target: &'a str, upto: &'a str },
}

/// Inside the reconcile write transaction: settle active (`outcome IS NULL`)
/// queue entries whose candidate is `commit`, plus any other active entries
/// matching `peer`. Already-ended entries (`canceled`, `rejected`, etc.) are
/// never overwritten to `landed`. Returns `(preferred_entry_id_for_event,
/// all_settled_entry_ids)` so the caller can drop `refs/aigit/cand/<id>` after
/// the transaction commits.
pub(crate) fn settle_landed(
    db: &Connection,
    commit: &str,
    prev_main: Option<&str>,
    peer: LandMatch<'_>,
) -> Result<(Option<i64>, Vec<i64>)> {
    let made = column::<i64>(
        db,
        "SELECT id FROM queue WHERE candidate=?1 AND outcome IS NULL ORDER BY id",
        [commit],
    )?;
    let mut settled_made = Vec::new();
    for &id in &made {
        if settle_one_landed_in(db, id, commit, prev_main)? {
            settled_made.push(id);
        }
    }
    let asked = match peer {
        LandMatch::Land { change, version } => column::<i64>(
            db,
            "SELECT id FROM queue
             WHERE change_id=?1 AND version=?2 AND kind='land' AND outcome IS NULL
             ORDER BY id",
            [change, version],
        )?,
        LandMatch::Revert { landing } => column::<i64>(
            db,
            "SELECT id FROM queue WHERE kind='revert' AND reverts=?1 AND outcome IS NULL ORDER BY id",
            [landing],
        )?,
        LandMatch::Rollback { target, upto } => column::<i64>(
            db,
            "SELECT id FROM queue
             WHERE kind='rollback' AND target=?1 AND upto=?2 AND outcome IS NULL
             ORDER BY id",
            [target, upto],
        )?,
    };
    let mut settled_peer = Vec::new();
    for &id in &asked {
        if settle_one_landed_in(db, id, commit, prev_main)? {
            settled_peer.push(id);
        }
    }
    let preferred = settled_made.last().or_else(|| settled_peer.last()).copied();
    let mut all = settled_made;
    all.extend(settled_peer);
    Ok((preferred, all))
}

fn settle_one_landed_in(
    db: &Connection,
    id: i64,
    landed_commit: &str,
    prev_main: Option<&str>,
) -> Result<bool> {
    let old_cand: Option<String> =
        one::<Option<String>>(db, "SELECT candidate FROM queue WHERE id=?1", [id])?.flatten();
    let moved = db.execute(
        "UPDATE queue
         SET outcome='landed', reason='', detail='null',
             candidate=?2, main_at=COALESCE(?3, main_at), ended=?4
         WHERE id=?1 AND outcome IS NULL",
        params![id, landed_commit, prev_main, now()],
    )? > 0;
    if moved
        && let Some(old) = old_cand.as_deref()
        && old != landed_commit
    {
        verdicts::delete_for_commit(db, old)?;
    }
    Ok(moved)
}
