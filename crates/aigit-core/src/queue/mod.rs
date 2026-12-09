//! Duties 3 and 4: queue, ask the hook, land atomically.
//!
//! Entries are handled one at a time by a single runner (a file lock makes
//! sure of that). The CLI starts a short-lived runner when it finds work.
//!
//! Here: reading the queue, and what the parts share. Asking for a landing,
//! taking one back, cancelling, asking again (`ops.rs`); how a request moves
//! from state to state (`state.rs`); the runner (`runner.rs`); what each kind
//! of request makes on main (`candidate.rs`, `rollback.rs`); asking the
//! programs at `pre-land` (`pre_land.rs`), and who holds a request before it
//! is canceled or replaced (`holders.rs`).
use crate::error::{Error, Result, err};
use crate::store::{Store, now, one, parsed};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

mod candidate;
mod health;
mod holders;
mod ops;
mod order;
mod pre_land;
pub(crate) mod rollback;
mod runner;
mod state;

pub(crate) use candidate::Made;
pub(crate) use health::infra_alarms;
pub(crate) use holders::{ask_cancel_holders, ask_replace_holders, first_holder};
pub(crate) use ops::{
    PreparedRevert, commit_cancel, commit_enqueue, commit_retry, commit_revert, prepare_revert,
    replace_target,
};
pub(crate) use pre_land::IN_HOOK;
pub use pre_land::{KEY, POINT};
pub(crate) use runner::lands_here;
pub use runner::run;
pub use state::{IN_LINE, WORKED_ON, is_in_line, is_worked_on};
pub(crate) use state::{NOT_LANDED, To, UNSTARTED, listed, shift, shift_all};

/// What a queue entry asks the runner to do.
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

const ENTRY_SELECT: &str =
    "SELECT q.id, q.change_id, q.version, q.message, q.state, q.reason, q.detail, q.candidate,
            q.main_at, q.attempts, q.enqueued, q.updated,
            rv.landing, rb.target, rb.upto, COALESCE(q.files, 0), q.request_id, q.kind,
            v.head, COALESCE(rv.who, rb.who)
     FROM queue q
     LEFT JOIN reverts rv ON q.kind='revert' AND rv.entry=q.id
     LEFT JOIN rollbacks rb ON q.kind='rollback' AND rb.entry=q.id
     LEFT JOIN versions v ON v.commit_sha=q.version";

pub(crate) const ASKED_ENTRY_SELECT: &str =
    "SELECT q.id, q.change_id, q.version, q.message, q.state, q.reason, q.detail, q.candidate,
            q.main_at, q.attempts, q.enqueued, q.updated,
            rv.landing, rb.target, rb.upto, COALESCE(q.files, 0), a.request_id, q.kind,
            v.head, COALESCE(rv.who, rb.who), a.withdrawn, a.version <> q.version
     FROM asked a
     JOIN queue q ON q.id=a.entry
     LEFT JOIN reverts rv ON q.kind='revert' AND rv.entry=q.id
     LEFT JOIN rollbacks rb ON q.kind='rollback' AND rb.entry=q.id
     LEFT JOIN versions v ON v.commit_sha=q.version";

fn entry_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let change: String = r.get(1)?;
    let change = (!change.is_empty()).then_some(change);
    let who: Option<String> = r.get(19)?;
    let who = who.map(parsed).unwrap_or(Value::Null);
    Ok(json!({
        "entry": r.get::<_, i64>(0)?, "change": change, "version": r.get::<_, String>(2)?,
        "message": r.get::<_, String>(3)?, "state": r.get::<_, String>(4)?, "reason": r.get::<_, String>(5)?,
        "detail": parsed(r.get(6)?), "candidate": r.get::<_, Option<String>>(7)?,
        "main_at": r.get::<_, Option<String>>(8)?, "attempts": r.get::<_, i64>(9)?,
        "enqueued": r.get::<_, i64>(10)?, "updated": r.get::<_, i64>(11)?,
        "reverts": r.get::<_, Option<String>>(12)?,
        "to": r.get::<_, Option<String>>(13)?, "upto": r.get::<_, Option<String>>(14)?,
        "files": r.get::<_, i64>(15)?, "request_id": r.get::<_, Option<String>>(16)?,
        "kind": r.get::<_, String>(17)?,
        "head": r.get::<_, Option<String>>(18)?,
        "who": who,
    }))
}

pub(crate) fn asked_entry_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let mut out = entry_from_row(r)?;
    out["withdrawn"] = json!(r.get::<_, i64>(20)? != 0);
    out["replaced"] = json!(r.get::<_, i64>(21)? != 0);
    Ok(out)
}

pub fn entry_json(db: &Connection, id: i64) -> Result<Option<Value>> {
    let sql = format!("{ENTRY_SELECT} WHERE q.id=?1");
    Ok(db
        .prepare_cached(&sql)?
        .query_row([id], entry_from_row)
        .optional()?)
}

/// An entry asked about by its number.
pub fn entry(store: &Store, id: i64) -> Result<Value> {
    let missing = || Error::new("not_found", format!("没有排队记录 {id}"));
    entry_json(&store.db, id)?.ok_or_else(missing)
}

/// Whether a `landed` queue entry is still live on `main` (reconciled first):
/// `None` when the entry is not `landed`; for `land`, whether an un-reverted
/// landing of `(change, version)` is on main; for `revert`, whether its target
/// landing is in `reverted`; for `rollback`, whether its candidate commit is on
/// main's first-parent line.
pub(crate) fn entry_live(store: &Store, entry: &Value, main: &str) -> Result<Option<bool>> {
    if entry["state"].as_str() != Some("landed") {
        return Ok(None);
    }
    match entry["kind"].as_str() {
        Some("land") => {
            let (Some(change), Some(version)) =
                (entry["change"].as_str(), entry["version"].as_str())
            else {
                return Ok(Some(false));
            };
            let live: bool = store
                .db
                .prepare_cached(
                    "SELECT EXISTS(
                   SELECT 1 FROM landings l
                   WHERE l.change_id=?1 AND l.version=?2
                     AND NOT EXISTS(SELECT 1 FROM reverted r WHERE r.landing=l.main_commit)
                 )",
                )?
                .query_row([change, version], |r| r.get(0))?;
            Ok(Some(live))
        }
        Some("revert") => {
            let Some(landing) = entry["reverts"].as_str() else {
                return Ok(Some(false));
            };
            let live: bool = store
                .db
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM reverted WHERE landing=?1)")?
                .query_row([landing], |r| r.get(0))?;
            Ok(Some(live))
        }
        Some("rollback") => match entry["candidate"].as_str() {
            Some(cand) => Ok(Some(store.git.is_first_parent_ancestor(cand, main)?)),
            None => Ok(Some(false)),
        },
        _ => Ok(None),
    }
}

/// The change's latest request to land a version, in whatever state; not
/// one that takes a landing back. While one is in line it is the newest of
/// them: the one that is not landing yet, if there is one behind one that
/// is (`order.rs`).
pub fn last_entry(db: &Connection, change: &str) -> Result<Option<Value>> {
    let sql = "SELECT q.id, q.change_id, q.version, q.message, q.state, q.reason, q.detail,
                      q.candidate, q.main_at, q.attempts, q.enqueued, q.updated,
                      NULL, NULL, NULL, COALESCE(q.files, 0), q.request_id, q.kind,
                      v.head, NULL
               FROM queue q
               LEFT JOIN versions v ON v.commit_sha=q.version
               WHERE q.change_id=?1 AND q.kind='land'
               ORDER BY q.id DESC LIMIT 1";
    Ok(db
        .prepare_cached(sql)?
        .query_row([change], entry_from_row)
        .optional()?)
}

/// What a request to the queue says besides what it asks for: the text
/// for the commit it makes, how many changed files its first line names
/// (0: none), and the request's own number, if it gave one.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub message: &'a str,
    pub files: i64,
    pub request_id: Option<&'a str>,
}

/// Inside a write: a new entry at the end of the line. Its number is made
/// durable before anyone is told it (`Store::hand_out`, by whoever answers).
pub(crate) fn add(
    db: &Connection,
    kind: Kind,
    change: &str,
    version: &str,
    asked: Asked,
) -> Result<i64> {
    db.execute(
        "INSERT INTO queue(change_id, version, message, files, request_id, kind, state, enqueued, updated)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?7)",
        params![
            change,
            version,
            asked.message,
            asked.files,
            asked.request_id,
            kind.as_str(),
            now()
        ],
    )?;
    Ok(db.last_insert_rowid())
}

/// The title of a change; empty for one not known.
pub(crate) fn title(db: &Connection, change: &str) -> Result<String> {
    Ok(one(db, "SELECT title FROM changes WHERE id=?1", [change])?.unwrap_or_default())
}

/// Delete `refs/aigit/cand/<id>` if it exists (no git spawn when absent
/// under `gix`).
pub(crate) fn delete_cand_ref(store: &Store, id: i64) {
    let name = format!("refs/aigit/cand/{id}");
    if store.git.has_ref(&name).unwrap_or(true) {
        store.git.delete_ref(&name);
    }
}

pub fn list(store: &Store, all: bool) -> Result<Value> {
    let filter = match all {
        true => String::new(),
        false => format!("WHERE q.state IN {}", listed(IN_LINE)),
    };
    let sql = format!("{ENTRY_SELECT} {filter} ORDER BY q.id");
    let mut stmt = store.db.prepare_cached(&sql)?;
    let entries: Vec<Value> = stmt
        .query_map([], entry_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({"entries": entries}))
}

/// A change's requests to land that a cancel would end now (`UNSTARTED`):
/// what closing it cancels.
pub(crate) fn unstarted_of(db: &Connection, change: &str) -> Result<Vec<i64>> {
    let sql = format!(
        "SELECT id FROM queue WHERE change_id=?1 AND state IN {} AND kind='land' ORDER BY id",
        listed(UNSTARTED)
    );
    crate::store::column(db, &sql, [change])
}
