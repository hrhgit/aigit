//! Duties 3 and 4: queue wanted landings, maintain candidates on main, check
//! verdicts, and atomically land (`docs/plan-queue.md`).
//!
//! The kernel never starts hook/plugin programs or timers; callers write
//! verdicts via `op: "verdict"` and the kernel advances the queue during
//! `pass` under `queue.lock`.
use crate::error::{Error, Result, err};
use crate::platform;
use crate::store::{Store, one, parsed};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

mod candidate;
mod ops;
mod order;
mod pass;
pub(crate) mod rollback;
mod state;
pub(crate) mod verdicts;

pub(crate) use candidate::Made;
pub(crate) use ops::{
    Asked, cancel, enqueue_land, enqueue_revert, enqueue_rollback, safe_rev, verdict,
};
pub(crate) use pass::{PassPhase, pass_after_reconcile, pass_locked};
pub(crate) use state::{End, end_entry_in, settle_landed_in};
pub use state::{IN_LINE, is_in_line};

/// Check name for `<data-dir>/hooks/pre-land`.
pub const PRE_LAND_HOOK: &str = "pre-land";

/// Git config key listing `pre-land` plugin check names.
pub const PRE_LAND_KEY: &str = "aigit.preLand";

/// What a queue entry asks to do on main.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Land,
    Revert,
    Rollback,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::Land => "land",
            Kind::Revert => "revert",
            Kind::Rollback => "rollback",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self> {
        match raw {
            "land" => Ok(Kind::Land),
            "revert" => Ok(Kind::Revert),
            "rollback" => Ok(Kind::Rollback),
            other => err("db", format!("不认识的队列请求种类：{other}")),
        }
    }
}

/// Checks required before landing: `"pre-land"` first if `<data-dir>/hooks/pre-land`
/// exists, followed by each unique name configured under `aigit.preLand`.
/// Always read fresh; never cached.
pub fn required_checks(store: &Store) -> Result<Vec<String>> {
    let mut checks = Vec::new();
    if platform::find_hook(&store.dir.join("hooks"), PRE_LAND_HOOK).is_some() {
        checks.push(PRE_LAND_HOOK.to_string());
    }
    for name in store.git.config_all(PRE_LAND_KEY)? {
        if !checks.contains(&name) {
            checks.push(name);
        }
    }
    Ok(checks)
}

/// Whether there is at least one active (`outcome IS NULL`) queue entry.
pub(crate) fn has_active(db: &Connection) -> Result<bool> {
    let found: i64 = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM queue WHERE outcome IS NULL)")?
        .query_row([], |r| r.get(0))?;
    Ok(found != 0)
}

const ENTRY_SELECT: &str =
    "SELECT q.id, q.kind, q.change_id, q.version, q.reverts, q.target, q.upto,
            q.who, q.message, q.files, q.enqueued, q.candidate, q.main_at,
            q.attempts, q.outcome, q.reason, q.detail, q.ended, v.head
     FROM queue q
     LEFT JOIN versions v ON v.commit_sha=q.version";

type RawEntryRow = (
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    i64,
    i64,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    String,
    String,
    Option<i64>,
    Option<String>,
);

fn decode_entry(db: &Connection, raw: RawEntryRow, required: &[String]) -> Result<Value> {
    let (
        id,
        kind,
        change_id,
        version,
        reverts,
        target,
        upto,
        who,
        message,
        files,
        enqueued,
        candidate,
        main_at,
        attempts,
        outcome,
        reason,
        detail,
        ended,
        head,
    ) = raw;
    let ver_for_checks = (kind == "land" && !version.is_empty()).then_some(version.as_str());
    let (checks, state) = verdicts::checks_and_state(
        db,
        required,
        outcome.as_deref(),
        candidate.as_deref(),
        ver_for_checks,
    )?;
    let change = (!change_id.is_empty()).then_some(change_id);
    let who = who.map(parsed).unwrap_or(Value::Null);
    Ok(json!({
        "entry": id,
        "kind": kind,
        "change": change,
        "version": version,
        "message": message,
        "state": state,
        "reason": reason,
        "detail": parsed(detail),
        "candidate": candidate,
        "main": main_at,
        "attempts": attempts,
        "enqueued": enqueued,
        "ended": ended,
        "reverts": reverts,
        "to": target,
        "upto": upto,
        "files": files,
        "head": head,
        "who": who,
        "checks": checks,
    }))
}

fn read_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawEntryRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
        r.get(14)?,
        r.get(15)?,
        r.get(16)?,
        r.get(17)?,
        r.get(18)?,
    ))
}

/// Format one queue entry as JSON (`op: "queue"` item).
pub(crate) fn entry_json(db: &Connection, id: i64, required: &[String]) -> Result<Option<Value>> {
    let sql = format!("{ENTRY_SELECT} WHERE q.id=?1");
    let raw = db
        .prepare_cached(&sql)?
        .query_row([id], read_raw)
        .optional()?;
    raw.map(|r| decode_entry(db, r, required)).transpose()
}

/// The change's latest `land` queue entry (if any), formatted for `changes` `with: ["queue"]`.
pub(crate) fn last_entry(
    db: &Connection,
    change: &str,
    required: &[String],
) -> Result<Option<Value>> {
    let sql =
        format!("{ENTRY_SELECT} WHERE q.change_id=?1 AND q.kind='land' ORDER BY q.id DESC LIMIT 1");
    let raw = db
        .prepare_cached(&sql)?
        .query_row([change], read_raw)
        .optional()?;
    raw.map(|r| decode_entry(db, r, required)).transpose()
}

/// Read-time state for a change's latest `land` entry (used by `changes` without
/// fetching the full `queue` object).
pub(crate) fn compute_active_land_state(
    db: &Connection,
    required: &[String],
    candidate: Option<&str>,
    version: Option<&str>,
) -> Result<&'static str> {
    verdicts::compute_active_state(db, required, candidate, version)
}

/// `op: "queue"` query: active entries by default, all with `all: true`, or a
/// single entry when `entry` is given.
pub(crate) fn list(store: &Store, all: bool, entry_id: Option<i64>) -> Result<Value> {
    let required = required_checks(store)?;
    store.read_snapshot(|db| {
        if let Some(id) = entry_id {
            let item = entry_json(db, id, &required)?
                .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?;
            return Ok(json!({"entries": [item]}));
        }
        let filter = if all { "" } else { "WHERE q.outcome IS NULL" };
        let sql = format!("{ENTRY_SELECT} {filter} ORDER BY q.id");
        let raw_list: Vec<RawEntryRow> = db
            .prepare_cached(&sql)?
            .query_map([], read_raw)?
            .collect::<rusqlite::Result<_>>()?;
        let mut entries = Vec::with_capacity(raw_list.len());
        for raw in raw_list {
            entries.push(decode_entry(db, raw, &required)?);
        }
        Ok(json!({"entries": entries}))
    })
}

/// The title of a change; empty for one not known.
pub(crate) fn title(db: &Connection, change: &str) -> Result<String> {
    Ok(one(db, "SELECT title FROM changes WHERE id=?1", [change])?.unwrap_or_default())
}

/// Delete `refs/aigit/cand/<id>` if it exists (no git spawn when absent under `gix`).
pub(crate) fn delete_cand_ref(store: &Store, id: i64) {
    let name = format!("refs/aigit/cand/{id}");
    if store.git.has_ref(&name).unwrap_or(true) {
        store.git.delete_ref(&name);
    }
}
