//! Duties 3 and 4: queue wanted landings, maintain candidates on main, check
//! verdicts, and atomically land (`docs/core/merge.md`).
//!
//! The kernel never starts hook/plugin programs or timers; callers write
//! verdicts via `op: "verdict"` and the kernel advances the queue during
//! `pass` under `queue.lock`.
use crate::error::{Error, Result, err};
use crate::platform;
use crate::store::Connection;
use crate::store::{Store, parsed};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

mod candidate;
#[cfg(feature = "native-store")]
mod native_ops;
#[cfg(feature = "native-store")]
mod native_pass;
#[cfg(feature = "native-store")]
mod native_state;
#[cfg(not(feature = "native-store"))]
mod ops;
mod order;
#[cfg(not(feature = "native-store"))]
mod pass;
pub(crate) mod rollback;
#[cfg(not(feature = "native-store"))]
mod state;
#[cfg(not(feature = "native-store"))]
pub(crate) mod verdicts;
#[cfg(feature = "native-store")]
pub(crate) mod verdicts {
    include!("native_verdicts.rs");
}
#[cfg(feature = "native-store")]
mod native;
#[cfg(feature = "native-store")]
pub(crate) use native::active_keys;
#[cfg(feature = "native-store")]
pub(crate) use native::active_land_ids;
#[cfg(feature = "native-store")]
pub(crate) use native::has_active;
#[cfg(feature = "native-store")]
pub(crate) use native::{entry_json, last_entry};

pub(crate) use candidate::{Made, prepare_land_merge};
#[cfg(feature = "native-store")]
pub(crate) use native_ops::{
    Asked, cancel, enqueue_land, enqueue_revert, enqueue_rollback, read_entry, safe_rev, verdict,
};
#[cfg(feature = "native-store")]
pub(crate) use native_pass::pass_locked;
#[cfg(feature = "native-store")]
pub(crate) use native_state::{End, LandMatch, end_entry_in, settle_landed};
#[cfg(not(feature = "native-store"))]
pub(crate) use ops::{
    Asked, cancel, enqueue_land, enqueue_revert, enqueue_rollback, read_entry, safe_rev, verdict,
};
#[cfg(not(feature = "native-store"))]
pub(crate) use pass::pass_locked;
#[cfg(not(feature = "native-store"))]
pub(crate) use state::{End, LandMatch, end_entry_in, settle_landed};

pub(crate) type ActiveLand = (i64, String, Option<String>);
pub(crate) type EndFields = (String, String, String, Option<String>);
pub(crate) type TerminalRow = (i64, String, String, String);
pub(crate) enum Selection<'a> {
    Id(i64),
    Active { head_only: bool },
    Target(&'a str),
}

pub(crate) struct NewEntry<'a> {
    pub request: LandMatch<'a>,
    pub change: &'a str,
    pub version: &'a str,
    pub message: &'a str,
    pub files: i64,
    pub who: Option<&'a str>,
}

/// Check name for `<data-dir>/hooks/pre-land`.
pub(crate) const PRE_LAND_HOOK: &str = "pre-land";

/// Git config key listing `pre-land` plugin check names.
pub(crate) const PRE_LAND_KEY: &str = "aigit.preLand";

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
pub(crate) fn required_checks(store: &Store) -> Result<Vec<String>> {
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
#[cfg(not(feature = "native-store"))]
pub(crate) fn has_active(db: &Connection) -> Result<bool> {
    let found: i64 = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM queue WHERE outcome IS NULL)")?
        .query_row([], |r| r.get(0))?;
    Ok(found != 0)
}

/// What the active (`outcome IS NULL`) entries can be settled by: their
/// candidates, and the `(change, version)` of the land entries. Active
/// entries are few; reconcile asks this once instead of once per landing.
pub(crate) struct ActiveKeys {
    pub candidates: HashSet<String>,
    pub lands: HashSet<(String, String)>,
}

#[cfg(not(feature = "native-store"))]
pub(crate) fn active_keys(db: &Connection) -> Result<ActiveKeys> {
    let mut keys = ActiveKeys {
        candidates: HashSet::new(),
        lands: HashSet::new(),
    };
    let mut stmt = db.prepare_cached(
        "SELECT candidate, kind, change_id, version FROM queue WHERE outcome IS NULL",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (candidate, kind, change, version) = row?;
        keys.candidates.extend(candidate);
        if kind == "land" {
            keys.lands.insert((change, version));
        }
    }
    Ok(keys)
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

/// Single structured representation used to format both `queue` rows and
/// external landings without a `queue` row into the canonical entry JSON.
#[derive(Serialize, Deserialize)]
pub(super) struct EntryFields {
    pub entry: Option<i64>,
    pub kind: String,
    pub change_id: String,
    pub version: String,
    pub message: String,
    pub outcome: Option<String>,
    pub reason: String,
    pub detail: Value,
    pub candidate: Option<String>,
    pub main: Option<String>,
    pub attempts: i64,
    pub enqueued: i64,
    pub ended: Option<i64>,
    pub reverts: Option<String>,
    pub to: Option<String>,
    pub upto: Option<String>,
    pub files: i64,
    pub head: Option<String>,
    pub who: Value,
}

#[cfg(feature = "native-store")]
pub(super) fn format_entry(db: &Connection, f: EntryFields, required: &[String]) -> Result<Value> {
    let ver_for_checks = (f.kind == "land" && !f.version.is_empty()).then_some(f.version.as_str());
    let (checks, state) = verdicts::checks_and_state(
        db,
        required,
        f.outcome.as_deref(),
        f.candidate.as_deref(),
        ver_for_checks,
    )?;
    Ok(json!({
        "entry": f.entry, "kind": f.kind, "change": (!f.change_id.is_empty()).then_some(f.change_id),
        "version": f.version, "message": f.message, "state": state, "reason": f.reason,
        "detail": f.detail, "candidate": f.candidate, "main": f.main, "attempts": f.attempts,
        "enqueued": f.enqueued, "ended": f.ended, "reverts": f.reverts, "to": f.to,
        "upto": f.upto, "files": f.files, "head": f.head, "who": f.who, "checks": checks
    }))
}

#[cfg(not(feature = "native-store"))]
pub(super) fn format_entry(db: &Connection, f: EntryFields, required: &[String]) -> Result<Value> {
    let ver_for_checks = (f.kind == "land" && !f.version.is_empty()).then_some(f.version.as_str());
    let (checks, state) = verdicts::checks_and_state(
        db,
        required,
        f.outcome.as_deref(),
        f.candidate.as_deref(),
        ver_for_checks,
    )?;
    let change = (!f.change_id.is_empty()).then_some(f.change_id);
    Ok(json!({
        "entry": f.entry,
        "kind": f.kind,
        "change": change,
        "version": f.version,
        "message": f.message,
        "state": state,
        "reason": f.reason,
        "detail": f.detail,
        "candidate": f.candidate,
        "main": f.main,
        "attempts": f.attempts,
        "enqueued": f.enqueued,
        "ended": f.ended,
        "reverts": f.reverts,
        "to": f.to,
        "upto": f.upto,
        "files": f.files,
        "head": f.head,
        "who": f.who,
        "checks": checks,
    }))
}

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
    format_entry(
        db,
        EntryFields {
            entry: Some(id),
            kind,
            change_id,
            version,
            message,
            outcome,
            reason,
            detail: parsed(detail),
            candidate,
            main: main_at,
            attempts,
            enqueued,
            ended,
            reverts,
            to: target,
            upto,
            files,
            head,
            who: who.map(parsed).unwrap_or(Value::Null),
        },
        required,
    )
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
#[cfg(not(feature = "native-store"))]
pub(crate) fn entry_json(db: &Connection, id: i64, required: &[String]) -> Result<Option<Value>> {
    let sql = format!("{ENTRY_SELECT} WHERE q.id=?1");
    let raw = db
        .prepare_cached(&sql)?
        .query_row([id], read_raw)
        .optional()?;
    raw.map(|r| decode_entry(db, r, required)).transpose()
}

/// The change's latest `land` queue entry (if any), formatted for `changes` `with: ["queue"]`.
#[cfg(not(feature = "native-store"))]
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
#[cfg(not(feature = "native-store"))]
pub(crate) fn compute_active_land_state(
    db: &Connection,
    required: &[String],
    candidate: Option<&str>,
    version: Option<&str>,
) -> Result<&'static str> {
    verdicts::compute_active_state(db, required, candidate, version)
}

#[cfg(feature = "native-store")]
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
#[cfg(not(feature = "native-store"))]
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

#[cfg(feature = "native-store")]
pub(crate) fn list(store: &Store, all: bool, entry_id: Option<i64>) -> Result<Value> {
    let required = required_checks(store)?;
    store.read_snapshot(|db| {
        if let Some(id) = entry_id {
            let item = entry_json(db, id, &required)?
                .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?;
            return Ok(json!({"entries": [item]}));
        }
        Ok(json!({"entries": native::list_entries(db, all, &required)?}))
    })
}
