//! Duties 3 and 4: queue wanted landings, maintain candidates on main, check
//! verdicts, and atomically land (`docs/core/merge.md`).
//!
//! The kernel never starts hook/plugin programs or timers; callers write
//! verdicts via `op: "verdict"` and the kernel advances the queue during
//! `pass` under `queue.lock`.
use crate::error::{Error, Result, err};
use crate::platform;
use crate::store::{Connection, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

mod candidate;
mod ops;
mod order;
mod pass;
mod records;
pub(crate) mod rollback;
mod state;
pub(crate) mod verdicts;
pub(crate) use candidate::{Made, prepare_land_merge};
pub(crate) use ops::{
    Asked, cancel, enqueue_land, enqueue_revert, enqueue_rollback, read_entry, safe_rev, verdict,
};
pub(crate) use pass::pass_locked;
pub(crate) use records::{
    active_keys, active_land_ids, entry_json, has_active, last_entry, latest_land_state,
};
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

/// What the active (`outcome IS NULL`) entries can be settled by: their
/// candidates, and the `(change, version)` of the land entries. Active
/// entries are few; reconcile asks this once instead of once per landing.
pub(crate) struct ActiveKeys {
    pub candidates: HashSet<String>,
    pub lands: HashSet<(String, String)>,
}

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
        Ok(json!({"entries": records::list_entries(db, all, &required)?}))
    })
}

type VerdictEntry = (i64, String, String, String, Option<String>);
