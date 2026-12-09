//! How a request moves from one state to another. Every change of state of
//! a queue entry goes through `shift`, and each target state says which of
//! the other fields it sets and which it clears, so that none is left over
//! from where the entry was before.
//!
//! In line: `queued` (waits for its turn), `asking` (the hook is asked about
//! its candidate), `landing` (main is being moved to it), `waiting` (a
//! hook said to wait). Done: `landed`, `rejected`, `canceled`, `noop`.
use crate::error::Result;
use crate::store::now;
use rusqlite::{Connection, params_from_iter, types::Value as Sql};
use serde_json::Value;

/// Every state of a request that has not left the line.
pub const IN_LINE: &[&str] = &["queued", "asking", "landing", "waiting"];
/// The states it can be taken back from: its landing has not begun.
pub(crate) const UNSTARTED: &[&str] = &["queued", "asking", "waiting"];
/// The states the runner can end it from (a waiting request is left alone).
pub const WORKED_ON: &[&str] = &["queued", "asking", "landing"];

/// Whether `state` is still in the queue (`queued`, `asking`, `landing`, or `waiting`).
pub fn is_in_line(state: &str) -> bool {
    IN_LINE.contains(&state)
}

/// Whether the runner is actively processing `state` (`queued`, `asking`, or `landing`).
pub fn is_worked_on(state: &str) -> bool {
    WORKED_ON.contains(&state)
}
/// Any state but landed: a candidate found in main has landed, whatever the
/// request's state says (it may have been canceled a moment too late).
pub(crate) const NOT_LANDED: &[&str] = &[
    "queued", "asking", "landing", "waiting", "rejected", "canceled", "noop",
];

/// Where a request goes, and what it carries there.
#[derive(Clone, Copy)]
pub(crate) enum To<'a> {
    /// In line to be asked (again): nothing of an earlier ask is kept.
    Queued,
    /// Its candidate on this main is being asked about: one more ask.
    Asking { candidate: &'a str, main: &'a str },
    /// A hook said to wait, and why.
    Waiting(&'a Value),
    /// The hook allowed it: main is moved to the candidate.
    Landing,
    /// Its candidate is in main. The candidate and main it was made on stay.
    Landed,
    /// Left the line otherwise: `rejected`, `canceled` or `noop`, why.
    Ended {
        state: &'static str,
        reason: &'a str,
        detail: &'a Value,
    },
}

impl To<'_> {
    /// The assignments, and their values in order.
    fn set(&self) -> (String, Vec<Sql>) {
        let text = |s: &str| Sql::Text(s.to_string());
        let (sql, args) = match self {
            To::Queued => (
                "state='queued', reason='', detail='null', candidate=NULL, main_at=NULL",
                vec![],
            ),
            To::Asking { candidate, main } => (
                "state='asking', reason='', detail='null', candidate=?, main_at=?, attempts=attempts+1",
                vec![text(candidate), text(main)],
            ),
            To::Waiting(detail) => (
                "state='waiting', reason='hook', detail=?",
                vec![text(&detail.to_string())],
            ),
            To::Landing => ("state='landing'", vec![]),
            To::Landed => ("state='landed', reason='', detail='null'", vec![]),
            To::Ended {
                state,
                reason,
                detail,
            } => (
                "state=?, reason=?, detail=?",
                vec![text(state), text(reason), text(&detail.to_string())],
            ),
        };
        (format!("{sql}, updated=?"), args)
    }
}

/// The SQL list of `states`, for `state IN (...)`.
pub(crate) fn listed(states: &[&str]) -> String {
    let quoted: Vec<String> = states.iter().map(|s| format!("'{s}'")).collect();
    format!("({})", quoted.join(", "))
}

/// Inside a write: move entry `id` to `to` if it is in one of `from`.
/// Terminal transitions clear any `queue_holders` rows in the same write.
/// Returns whether it moved.
pub(crate) fn shift(db: &Connection, id: i64, from: &[&str], to: To) -> Result<bool> {
    let (set, mut args) = to.set();
    args.push(Sql::Integer(now()));
    args.push(Sql::Integer(id));
    let sql = format!(
        "UPDATE queue SET {set} WHERE id=? AND state IN {}",
        listed(from)
    );
    let moved = db.execute(&sql, params_from_iter(args))? > 0;
    if moved && matches!(to, To::Landed | To::Ended { .. }) {
        super::holders::clear_entry(db, id)?;
    }
    Ok(moved)
}

/// Inside a write: move every entry `ids` names to `to`, those in one of
/// `from`. Returns the ones that moved.
pub(crate) fn shift_all(db: &Connection, ids: &[i64], from: &[&str], to: To) -> Result<Vec<i64>> {
    let mut moved = vec![];
    for &id in ids {
        if shift(db, id, from, to)? {
            moved.push(id);
        }
    }
    Ok(moved)
}
