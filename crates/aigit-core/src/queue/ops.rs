//! What is asked of the queue: a landing, taking one back, cancelling,
//! asking the hook again. Each is the part of a request that writes, inside
//! its transaction (`request/`).
use super::rollback;
use super::{Asked, IN_LINE, Kind, To, UNSTARTED, add, entry_json, listed, order, shift};
use crate::error::{Error, Result, err};
use crate::names::{self, Who};
use crate::store::{Store, event, one, row, rows};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// If `commit_enqueue(change, version)` would replace an existing `queued` or
/// `waiting` entry in place, return that entry's id so its holders can be asked
/// (`stage: "cancel"`) before taking the write lock.
pub(crate) fn replace_target(db: &Connection, change: &str, version: &str) -> Result<Option<i64>> {
    let sql = "SELECT change_id, seq FROM versions WHERE commit_sha=?1";
    let owner: Option<(String, i64)> = row(db, sql, [version])?;
    let Some(seq) = owner.filter(|(c, _)| c == change).map(|(_, seq)| seq) else {
        return Ok(None);
    };
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    if state.as_deref() != Some("open") {
        return Ok(None);
    }
    let sql = format!(
        "SELECT id, version, state FROM queue WHERE change_id=?1 AND state IN {} AND kind='land' ORDER BY id",
        listed(IN_LINE)
    );
    let active: Vec<(i64, String, String)> = rows(db, &sql, [change])?;
    if active.iter().any(|(_, v, _)| v == version) {
        return Ok(None);
    }
    if order::newer_than(db, change, None, seq)?.is_some() {
        return Ok(None);
    }
    Ok(active
        .iter()
        .find(|(_, _, s)| matches!(s.as_str(), "queued" | "waiting"))
        .map(|(id, _, _)| *id))
}

/// Pure-SQLite write transaction for `enqueue`, by the one rule of
/// `order.rs`: the version asked for already in line is that request; one
/// older than a version in line or landed is refused; one newer than the
/// change's request that is not being asked about or landing yet takes its
/// place; otherwise it goes in line at the end.
pub(crate) fn commit_enqueue(
    db: &Connection,
    change: &str,
    version: &str,
    asked: Asked,
) -> Result<i64> {
    let sql = "SELECT change_id, seq FROM versions WHERE commit_sha=?1";
    let owner: Option<(String, i64)> = row(db, sql, [version])?;
    let Some(seq) = owner.filter(|(c, _)| c == change).map(|(_, seq)| seq) else {
        return err("not_found", "这个改动没有这个版本");
    };
    let state: Option<String> = one(db, "SELECT state FROM changes WHERE id=?1", [change])?;
    if state.as_deref() != Some("open") {
        return err("closed", "这个改动已经关闭");
    }
    let sql = format!(
        "SELECT id, version, state FROM queue WHERE change_id=?1 AND state IN {} AND kind='land' ORDER BY id",
        listed(IN_LINE)
    );
    let active: Vec<(i64, String, String)> = rows(db, &sql, [change])?;
    if let Some((id, _, _)) = active.iter().find(|(_, v, _)| v == version) {
        return Ok(*id); // already asked for
    }
    if let Some(newer) = order::newer_than(db, change, None, seq)? {
        return Err(order::older(newer));
    }
    if let Some((id, old, _)) = active
        .iter()
        .find(|(_, _, s)| matches!(s.as_str(), "queued" | "waiting"))
    {
        if let Some(by) = super::holders::first_holder(db, *id)? {
            return Err(super::holders::held_in_tx(*id, &by));
        }
        // Not started yet: keep the place in line, land the newer version
        // instead. It is the same request: how often it was asked about and
        // since when it is in line stay (`attempts`, `enqueued`, `alarmed`),
        // or asking again and again would start the count over each time.
        // The request it is now is the one that asked for this version.
        shift(db, *id, &["queued", "waiting"], To::Queued)?;
        db.execute(
            "UPDATE queue SET version=?2, message=?3, files=?4, request_id=?5 WHERE id=?1",
            params![id, version, asked.message, asked.files, asked.request_id],
        )?;
        let data = json!({"entry": id, "kind": "land", "version": version, "replaces": old,
                          "request_id": asked.request_id});
        event(db, "enqueued", Some(change), data)?;
        return Ok(*id);
    }
    let id = add(db, Kind::Land, change, version, asked)?;
    let data = json!({"entry": id, "kind": "land", "version": version,
                      "request_id": asked.request_id});
    event(db, "enqueued", Some(change), data)?;
    Ok(id)
}

/// Inside a write transaction: move entry `id` from `from` to `to`; when it
/// moved, say `kind` with `data` of its change. Returns whether it moved.
fn shift_in(
    db: &Connection,
    id: i64,
    from: &[&str],
    to: To,
    kind: &str,
    data: Value,
) -> Result<bool> {
    if shift(db, id, from, to)? {
        let change: Option<String> = one(db, "SELECT change_id FROM queue WHERE id=?1", [id])?;
        let change = change.as_deref().filter(|c| !c.is_empty());
        event(db, kind, change, data)?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn commit_cancel(db: &Connection, id: i64) -> Result<(Value, bool)> {
    let kind: String =
        one(db, "SELECT kind FROM queue WHERE id=?1", [id])?.unwrap_or_else(|| "land".to_string());
    let to = To::Ended {
        state: "canceled",
        reason: "canceled",
        detail: &Value::Null,
    };
    let moved = shift_in(
        db,
        id,
        UNSTARTED,
        to,
        "canceled",
        json!({"entry": id, "kind": kind}),
    )?;
    let out =
        entry_json(db, id)?.ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?;
    Ok((out, moved))
}

/// The request as it is now, and `retried`: whether this put it back in
/// line. One that was not waiting (queued already, asked about, ended) is
/// left as it is.
pub(crate) fn commit_retry(db: &Connection, id: i64) -> Result<Value> {
    let kind: String =
        one(db, "SELECT kind FROM queue WHERE id=?1", [id])?.unwrap_or_else(|| "land".to_string());
    let data = json!({"entry": id, "kind": kind, "retry": true});
    let moved = shift_in(db, id, &["waiting"], To::Queued, "enqueued", data)?;
    let mut out =
        entry_json(db, id)?.ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?;
    out["retried"] = json!(moved);
    Ok(out)
}

/// Prepared facts for a single-landing `revert`, resolved outside SQLite's write lock.
pub(crate) struct PreparedRevert {
    pub landing: Option<String>,
    pub change: Option<String>,
    pub message: String,
    pub who_text: String,
    pub request_id: Option<String>,
}

pub(crate) fn prepare_revert(
    store: &Store,
    landing: Option<&str>,
    change: Option<&str>,
    message: &str,
    who: Option<Who>,
    request_id: Option<&str>,
) -> Result<PreparedRevert> {
    store.reconcile_for_write()?;
    let change = change
        .map(|c| crate::publish::resolve(&store.db, c))
        .transpose()?;
    let initiator = match who {
        Some(w) => w,
        None => names::local_who(store, &store.git)?,
    };
    Ok(PreparedRevert {
        landing: landing.map(str::to_string),
        change,
        message: message.to_string(),
        who_text: initiator.to_json().to_string(),
        request_id: request_id.map(str::to_string),
    })
}

pub(crate) fn commit_revert(db: &Connection, p: &PreparedRevert) -> Result<i64> {
    let found: Option<(String, String, String)> = match (p.landing.as_deref(), p.change.as_deref())
    {
        (Some(landing), _) => row(
            db,
            "SELECT main_commit, change_id, version FROM landings WHERE main_commit=?1",
            [landing],
        )?,
        (None, Some(change)) => row(
            db,
            concat!(
                "SELECT l.main_commit, l.change_id, l.version FROM landings l ",
                "WHERE l.change_id=?1 AND ",
                crate::store::live_landing!(),
                " ORDER BY l.rowid DESC LIMIT 1"
            ),
            [change],
        )?,
        (None, None) => return err("usage", "请求要说撤回哪一次落地：landing 或 change"),
    };
    let Some((landing, change, version)) = found else {
        return err("not_found", "主干上没有这次落地");
    };
    let sql = "SELECT main_commit FROM reverted WHERE landing=?1";
    if let Some(by) = one::<String>(db, sql, [&landing])? {
        let text = format!("这次落地已经被 {} 撤回了", rollback::short(&by));
        return Err(Error::new("reverted", text).with(json!({"landing": landing, "by": by})));
    }
    let sql = format!(
        "SELECT q.id FROM queue q JOIN reverts r ON r.entry=q.id
         WHERE r.landing=?1 AND q.state IN {}",
        listed(IN_LINE)
    );
    let asked = one(db, &sql, [&landing])?;
    if let Some(id) = asked {
        return Ok(id); // already asked for
    }
    let asked = Asked {
        message: &p.message,
        files: 0,
        request_id: p.request_id.as_deref(),
    };
    let id = add(db, Kind::Revert, &change, &version, asked)?;
    db.execute(
        "INSERT INTO reverts(entry, landing, who) VALUES(?1, ?2, ?3)",
        params![id, landing, p.who_text],
    )?;
    let data = json!({"entry": id, "kind": "revert", "version": version, "reverts": landing,
                      "request_id": p.request_id});
    event(db, "enqueued", Some(&change), data)?;
    Ok(id)
}
