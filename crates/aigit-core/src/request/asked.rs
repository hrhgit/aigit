//! Which queue entry each request that asks the queue for something got
//! (`enqueue`, `revert`): kept for good, not 7 days like other answers.
//!
//! A request that finds what it asks for already in line is told that
//! entry, and the entry keeps the number of the request that put it there
//! (`queue.request_id`). The others that got it are written down here too,
//! so whoever sent one learns, however late, and whatever became of the
//! entry since, what it got: sending it again gets the same entry
//! (`lookup`), asking by its number finds it (`entry` with `request_id`),
//! listing by prefix finds active requests (`queue` with `request_prefix`),
//! and a cancel with `if_request` withdraws only that request, canceling
//! the entry only once every requester on it has withdrawn.
use crate::error::{Error, Result, err};
use crate::queue;
use crate::store::{one, row};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Whether `op` asks the queue for an entry.
pub(super) fn queues(op: &str) -> bool {
    matches!(op, "enqueue" | "revert")
}

/// Inside the write that answered request `id` (with content `digest`):
/// the entry and version it got.
pub(super) fn note(db: &Connection, id: &str, digest: &str, answer: &Value) -> Result<()> {
    let (Some(entry), Some(version)) = (answer["entry"].as_i64(), answer["version"].as_str())
    else {
        return Ok(());
    };
    db.prepare_cached(
        "INSERT OR IGNORE INTO asked(request_id, entry, version, digest) VALUES(?1, ?2, ?3, ?4)",
    )?
    .execute(params![id, entry, version, digest])?;
    Ok(())
}

/// Whether `id` was canceled before it ever got a queue entry.
pub(super) fn is_withdrawn_unqueued(db: &Connection, id: &str) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM withdrawn_requests WHERE request_id=?1)")?
        .query_row([id], |r| r.get(0))?)
}

/// The queue entry `id` got, if it has ever been queued.
pub(super) fn entry_id_of(db: &Connection, id: &str) -> Result<Option<i64>> {
    one(db, "SELECT entry FROM asked WHERE request_id=?1", [id])
}

/// Answer shape for a request id canceled before it ever got a queue entry
/// (used by both `cancel {if_request}` and `entry {request_id}`).
pub(super) fn withdrawn_unqueued_json(id: &str) -> Value {
    json!({
        "entry": Value::Null,
        "request_id": id,
        "state": "canceled",
        "withdrawn": true,
        "replaced": false,
        "queued": false,
        "live": Value::Null,
    })
}

/// The entry request `id` got, as it is now; `None` when it got none.
/// Refused with `withdrawn` when `id` was canceled before it ever entered
/// the queue (regardless of content), or when `id` was used for a request
/// of other content, or the record is from before contents were kept.
pub(super) fn lookup(db: &Connection, id: &str, digest: &str) -> Result<Option<Value>> {
    let sql = "SELECT entry, version, digest, withdrawn FROM asked WHERE request_id=?1";
    let Some((entry, asked_ver, previous, withdrawn)) =
        row::<(i64, String, String, i64)>(db, sql, [id])?
    else {
        if is_withdrawn_unqueued(db, id)? {
            return Err(
                Error::new("withdrawn", format!("请求号 {id} 已经撤回，不再入队"))
                    .with(json!({"request_id": id})),
            );
        }
        return Ok(None);
    };
    if previous.is_empty() {
        return err(
            "request_unknown",
            format!("旧记录没有保存请求号 {id} 的内容，无法核对"),
        );
    }
    if previous != digest {
        return err(
            "request_reused",
            format!("请求号 {id} 已用于内容不同的请求"),
        );
    }
    let Some(mut out) = queue::entry_json(db, entry)? else {
        return Ok(None);
    };
    if withdrawn != 0 {
        out["withdrawn"] = json!(true);
    }
    if out["version"].as_str() != Some(asked_ver.as_str()) {
        out["replaced"] = json!(true);
    }
    Ok(Some(out))
}

/// The entry request `id` got, as it is now (`entry` with `request_id`).
pub(super) fn entry_of(db: &Connection, id: &str) -> Result<Value> {
    let sql = "SELECT entry, version, withdrawn FROM asked WHERE request_id=?1";
    let missing = || Error::new("not_found", format!("请求号 {id} 没有排过队"));
    let Some((entry, asked_ver, withdrawn)) = row::<(i64, String, i64)>(db, sql, [id])? else {
        if is_withdrawn_unqueued(db, id)? {
            return Ok(withdrawn_unqueued_json(id));
        }
        return Err(missing());
    };
    let mut out = queue::entry_json(db, entry)?.ok_or_else(missing)?;
    let replaced = out["version"].as_str() != Some(asked_ver.as_str());
    out["withdrawn"] = json!(withdrawn != 0);
    out["replaced"] = json!(replaced);
    out["queued"] = json!(true);
    Ok(out)
}

/// Smallest UTF-8 string strictly greater than every string starting with
/// `prefix`, for an index range seek (`request_id >= prefix AND request_id < upper`).
/// `None` when `prefix` is empty or consists solely of `'\u{10FFFF}'`.
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(c) = chars.pop() {
        let next = match c as u32 {
            0x10_FFFF => continue,
            0xD7FF => 0xE000,
            n => n + 1,
        };
        if let Some(ch) = char::from_u32(next) {
            chars.push(ch);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Queue entries requested with a `request_id` starting with `prefix` (from
/// `asked`, so merged requests are included under their own `request_id`).
/// When `all` is false, only active (in-line, un-withdrawn, un-replaced)
/// requests are returned.
pub(super) fn list_by_prefix(db: &Connection, prefix: &str, all: bool) -> Result<Value> {
    let active = if all {
        String::new()
    } else {
        format!(
            "AND q.state IN {} AND a.withdrawn=0 AND a.version=q.version",
            queue::listed(queue::IN_LINE)
        )
    };
    let entries: Vec<Value> = match prefix_upper_bound(prefix) {
        Some(upper) => {
            let sql = format!(
                "{} WHERE a.request_id>=?1 AND a.request_id<?2 {active} ORDER BY q.id, a.request_id",
                queue::ASKED_ENTRY_SELECT
            );
            let mut stmt = db.prepare_cached(&sql)?;
            stmt.query_map(params![prefix, upper], queue::asked_entry_from_row)?
                .collect::<rusqlite::Result<_>>()?
        }
        None => {
            let sql = format!(
                "{} WHERE a.request_id>=?1 {active} ORDER BY q.id, a.request_id",
                queue::ASKED_ENTRY_SELECT
            );
            let mut stmt = db.prepare_cached(&sql)?;
            stmt.query_map([prefix], queue::asked_entry_from_row)?
                .collect::<rusqlite::Result<_>>()?
        }
    };
    Ok(json!({"entries": entries}))
}

/// Verified state of `cancel(entry, if_request)` against `asked` and `queue`.
pub(super) struct CancelCheck {
    pub state: String,
    pub withdrawn: bool,
    pub has_others: bool,
}

/// Inside a cancel of `entry` said to be for what request `id` asked for:
/// refused when that request did not get this entry, or the entry has had
/// another version put in its place since. Otherwise reports whether `id`
/// was already withdrawn and whether other active requesters still want it.
pub(super) fn check_cancel(db: &Connection, entry: i64, id: &str) -> Result<CancelCheck> {
    let sql = "SELECT entry, version, withdrawn FROM asked WHERE request_id=?1";
    let got: Option<(i64, String, i64)> = row(db, sql, [id])?;
    let sql = "SELECT version, request_id, state FROM queue WHERE id=?1";
    let now: Option<(String, Option<String>, String)> = row(db, sql, [entry])?;
    match (&got, &now) {
        (Some((e, asked, withdrawn)), Some((version, owner_rid, state)))
            if *e == entry && asked == version =>
        {
            let other_asked: bool = db
                .prepare_cached(
                    "SELECT EXISTS(
                       SELECT 1 FROM asked
                       WHERE entry=?1 AND version=?2 AND withdrawn=0 AND request_id<>?3
                     )",
                )?
                .query_row(params![entry, version, id], |r| r.get(0))?;
            let has_others = other_asked || owner_rid.is_none();
            Ok(CancelCheck {
                state: state.clone(),
                withdrawn: *withdrawn != 0,
                has_others,
            })
        }
        (Some((e, _, _)), _) if *e == entry => {
            let text = format!(
                "第 {entry} 号已经换成了别的请求要落的版本，不是请求号 {id} 要落的那一版，不取消"
            );
            let (version, request_id) = now.map(|(v, r, _)| (Some(v), r)).unwrap_or((None, None));
            let data = json!({"entry": entry, "version": version, "request_id": request_id});
            Err(Error::new("replaced", text).with(data))
        }
        _ => {
            let text = format!("第 {entry} 号不是请求号 {id} 排的，不取消");
            let (version, request_id) = now.map(|(v, r, _)| (Some(v), r)).unwrap_or((None, None));
            let data = json!({"entry": entry, "version": version, "request_id": request_id});
            Err(Error::new("replaced", text).with(data))
        }
    }
}

/// Inside a write transaction: mark request `id` as withdrawn.
pub(super) fn mark_withdrawn(db: &Connection, id: &str) -> Result<()> {
    db.prepare_cached("UPDATE asked SET withdrawn=1 WHERE request_id=?1")?
        .execute([id])?;
    Ok(())
}

/// Inside a write transaction: record that `id` was canceled before it ever
/// got a queue entry. Returns whether a new record was inserted.
pub(super) fn mark_withdrawn_unqueued(db: &Connection, id: &str) -> Result<bool> {
    let n = db
        .prepare_cached(
            "INSERT OR IGNORE INTO withdrawn_requests(request_id, time) VALUES(?1, ?2)",
        )?
        .execute(params![id, crate::store::now()])?;
    Ok(n > 0)
}
