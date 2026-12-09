//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
mod asked;
mod dispatch;

use crate::error::{Error, Result, err};
use crate::store::{Store, failpoint, now, row, test_pause};
use crate::{publish, queue, rollback};
use dispatch::{execute_read, prepare_write};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

/// Which way of writing requests this center reads: every one from 1 up to
/// this. A request says which it is written for in `protocol`; a request
/// that does not say is written for 1, the first. One that is written for a
/// newer way than this is refused, never guessed at: the center and whoever
/// sends to it (a plugin, another machine) need not be the same aigit.
pub const PROTOCOL: i64 = 1;

/// The way `req` is written, if this center reads it.
fn protocol(req: &Value) -> Result<i64> {
    let written = match req.get("protocol") {
        None => 1,
        // A whole number too big to hold is a newer way all the same.
        Some(v) if v.is_i64() || v.is_u64() => v.as_i64().unwrap_or(i64::MAX),
        Some(_) => return err("usage", "请求的 protocol 要是整数"),
    };
    if !(1..=PROTOCOL).contains(&written) {
        let said = &req["protocol"];
        let text = format!(
            "这个请求是按第 {said} 版的格式写的，这个中心只认第 1 到第 {PROTOCOL} 版：升级中心的 aigit，或者按第 {PROTOCOL} 版写"
        );
        let data = json!({"protocol": said, "oldest": 1, "newest": PROTOCOL});
        return Err(Error::new("protocol", text).with(data));
    }
    Ok(written)
}

/// What can be told of a request before anything is done for it: whether
/// this center reads the way it is written, and that its id is a string.
/// Refused here, it has done nothing, not even what a command does first.
pub fn check(req: &Value) -> Result<()> {
    protocol(req)?;
    let id = req.get("request_id");
    if id.is_some_and(|id| !id.is_string() && !id.is_null()) {
        return err("usage", "请求的 request_id 要是字符串");
    }
    Ok(())
}

/// Check if an unexpired answer is already recorded for `id`.
fn lookup_request(db: &Connection, id: &str, digest: &str, cutoff: i64) -> Result<Option<Value>> {
    let sql = "SELECT digest, response FROM requests WHERE id=?1 AND time>=?2";
    if let Some((previous, response)) = row::<(String, String)>(db, sql, params![id, cutoff])? {
        // Old rows have no original content to compare against.
        if previous.is_empty() {
            let text = format!("旧记录没有保存请求号 {id} 的内容，无法核对");
            return err("request_unknown", text);
        }
        if previous != digest {
            let text = format!("请求号 {id} 已用于内容不同的请求");
            return err("request_reused", text);
        }
        return Ok(Some(serde_json::from_str(&response)?));
    }
    Ok(None)
}

enum Post {
    None,
    EntryLive,
    DeleteCandRefs(Vec<i64>),
    RefreshPublish { change: String, added: bool },
}

/// Attach `live` (matching `op:"entry"`) to any single-entry answer.
/// When `state == "landed"`, reconciles main first if `main` was not already reconciled.
pub(super) fn entry_answer(store: &Store, out: Value, main: Option<&str>) -> Result<Value> {
    let live = if out["state"].as_str() == Some("landed") {
        match main {
            Some(m) => queue::entry_live(store, &out, m)?,
            None => {
                let m = store.reconcile()?;
                queue::entry_live(store, &out, &m)?
            }
        }
    } else {
        None
    };
    Ok(with_live(out, live))
}

fn with_live(mut out: Value, live: Option<bool>) -> Value {
    out["live"] = json!(live);
    out
}

pub(super) enum PreparedWrite {
    Publish(Box<publish::PreparedPublish>),
    Close {
        change: String,
        reason: String,
        unless_queued: bool,
        machine: String,
        merge_rules: String,
    },
    Enqueue {
        change: String,
        version: String,
        message: String,
        files: i64,
        request_id: Option<String>,
    },
    Rollback(rollback::PreparedRollback),
    Revert(queue::PreparedRevert),
    Cancel {
        /// `None` when canceling solely by `if_request`.
        id: Option<i64>,
        /// Only if the entry is still what this request asked for (`asked.rs`).
        if_request: Option<String>,
        /// Whether holders were already asked in `prepare_write`.
        asked_holders: bool,
    },
    Retry {
        id: i64,
    },
    /// Done while preparing (`advance` moves main itself): only the answer is left to keep.
    Ready(Value),
}

impl PreparedWrite {
    /// Inside the write: what it answers, what is left to do after it, and
    /// whether it changed anything (left an event: every write that moves a
    /// change, the queue or main says so with one).
    fn commit(&self, store: &Store, db: &Connection) -> Result<(Value, Post, bool)> {
        let newest = || -> Result<i64> {
            Ok(db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?)
        };
        let before = newest()?;
        let (answer, post, extra_moved) = self.commit_in(db)?;
        let moved = extra_moved || newest()? > before;
        // What a write answers is on the disk before it is told: a queue
        // number handed out, a request said to be canceled or withdrawn. One
        // that moved nothing has nothing of its own to hand out (`close` with
        // `unless_queued` that found a request in line, a `cancel` of one
        // already landing), and waits on no disk.
        if moved && !matches!(self, PreparedWrite::Publish(_)) {
            store.hand_out(db)?;
        }
        Ok((answer, post, moved))
    }

    fn commit_in(&self, db: &Connection) -> Result<(Value, Post, bool)> {
        match self {
            PreparedWrite::Publish(prep) => {
                let added = publish::commit_publish(db, prep)?;
                // `requests.response` only keeps what `publish::after_replay`
                // needs (`added`); the full status is computed fresh after
                // conflict refresh (or on replay).
                Ok((
                    json!({"added": added}),
                    Post::RefreshPublish {
                        change: prep.change.clone(),
                        added,
                    },
                    false,
                ))
            }
            PreparedWrite::Close {
                change,
                reason,
                unless_queued,
                machine,
                merge_rules,
            } => {
                let canceled = publish::commit_close(db, change, reason, *unless_queued)?;
                let out = publish::status_in(db, change, machine, merge_rules)?;
                let post = if canceled.is_empty() {
                    Post::None
                } else {
                    Post::DeleteCandRefs(canceled)
                };
                Ok((out, post, false))
            }
            PreparedWrite::Enqueue {
                change,
                version,
                message,
                files,
                request_id,
            } => {
                let asked = queue::Asked {
                    message,
                    files: *files,
                    request_id: request_id.as_deref(),
                };
                let id = queue::commit_enqueue(db, change, version, asked)?;
                let out = queue::entry_json(db, id)?
                    .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))?;
                Ok((with_live(out, None), Post::None, false))
            }
            PreparedWrite::Rollback(prep) => {
                let id = rollback::commit_enqueue(db, prep)?;
                let out = queue::entry_json(db, id)?
                    .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))?;
                Ok((with_live(out, None), Post::None, false))
            }
            PreparedWrite::Revert(prep) => {
                let id = queue::commit_revert(db, prep)?;
                let out = queue::entry_json(db, id)?
                    .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))?;
                Ok((with_live(out, None), Post::None, false))
            }
            PreparedWrite::Cancel {
                id,
                if_request,
                asked_holders,
            } => commit_cancel_request(db, *id, if_request.as_deref(), *asked_holders),
            PreparedWrite::Retry { id } => {
                let out = queue::commit_retry(db, *id)?;
                if out["retried"] == true {
                    Ok((with_live(out, None), Post::None, false))
                } else {
                    Ok((out, Post::EntryLive, false))
                }
            }
            PreparedWrite::Ready(value) => Ok((value.clone(), Post::None, false)),
        }
    }
}

fn commit_cancel_request(
    db: &Connection,
    id: Option<i64>,
    if_request: Option<&str>,
    asked_holders: bool,
) -> Result<(Value, Post, bool)> {
    match (id, if_request) {
        (Some(id), None) => {
            let (out, moved) = queue::commit_cancel(db, id)?;
            if moved {
                Ok((with_live(out, None), Post::DeleteCandRefs(vec![id]), false))
            } else {
                Ok((out, Post::EntryLive, false))
            }
        }
        (Some(id), Some(request)) => {
            commit_cancel_entry_for_request(db, id, request, asked_holders)
        }
        (None, Some(request)) => match asked::entry_id_of(db, request)? {
            Some(id) => commit_cancel_entry_for_request(db, id, request, asked_holders),
            None => {
                let added = asked::mark_withdrawn_unqueued(db, request)?;
                Ok((asked::withdrawn_unqueued_json(request), Post::None, added))
            }
        },
        (None, None) => err("usage", "请求缺少字段 entry"),
    }
}

fn commit_cancel_entry_for_request(
    db: &Connection,
    id: i64,
    request: &str,
    asked_holders: bool,
) -> Result<(Value, Post, bool)> {
    let check = asked::check_cancel(db, id, request)?;
    let missing = || Error::new("not_found", format!("没有排队记录 {id}"));
    if check.withdrawn {
        let mut out = queue::entry_json(db, id)?.ok_or_else(missing)?;
        out["withdrawn"] = json!(true);
        out["queued"] = json!(true);
        return Ok((out, Post::EntryLive, false));
    }
    if !queue::UNSTARTED.contains(&check.state.as_str()) {
        let mut out = queue::entry_json(db, id)?.ok_or_else(missing)?;
        out["withdrawn"] = json!(false);
        out["queued"] = json!(true);
        return Ok((out, Post::EntryLive, false));
    }
    if check.has_others {
        asked::mark_withdrawn(db, request)?;
        let mut out = queue::entry_json(db, id)?.ok_or_else(missing)?;
        out["withdrawn"] = json!(true);
        out["queued"] = json!(true);
        return Ok((with_live(out, None), Post::None, true));
    }
    if !asked_holders && queue::first_holder(db, id)?.is_some() {
        return err(
            "busy",
            "刚才别的请求也撤回了，需要再问一次拿着这条请求的插件",
        );
    }
    asked::mark_withdrawn(db, request)?;
    let (mut out, moved) = queue::commit_cancel(db, id)?;
    out["withdrawn"] = json!(true);
    out["queued"] = json!(true);
    let post = if moved {
        Post::DeleteCandRefs(vec![id])
    } else {
        Post::None
    };
    Ok((with_live(out, None), post, true))
}

enum WriteOutcome {
    Cached(Value),
    Fresh(Value, Post),
}

/// One request, answered. Every event number in the answer (`next`,
/// `last_event`, any `opened_seq`) is on the disk before it leaves: a number
/// lost to a power cut would be given again to another event, and whoever
/// kept it would pass that one by (`Store::durable_to`; nothing is written
/// when they are already there). When the request asks for `on_disk: true`,
/// handed-out sequence numbers are capped to `events_durable` instead of
/// flushing WAL to disk.
pub fn handle(store: &Store, req: &Value) -> Result<Value> {
    let mut answer = answer(store, req)?;
    if wants_on_disk(req) {
        cap_on_disk(&mut answer, store.durable_events()?);
    } else {
        store.durable_to(handed(&answer))?;
    }
    Ok(answer)
}

fn wants_on_disk(req: &Value) -> bool {
    req.get("on_disk").and_then(Value::as_bool) == Some(true)
        || req
            .get("events")
            .and_then(|e| e.get("on_disk"))
            .and_then(Value::as_bool)
            == Some(true)
}

/// Cap sequence numbers in `answer` to `durable` (`events_durable`) when the
/// caller requested `on_disk: true`: `next` and `last_event` clamp to
/// `durable`, and any `opened_seq > durable` becomes `null` (never inventing
/// a seq that belongs to another event).
fn cap_on_disk(answer: &mut Value, durable: i64) {
    fn cap_opened(v: &mut Value, durable: i64) {
        match v {
            Value::Object(map) => {
                for (k, val) in map.iter_mut() {
                    if k == "opened_seq" {
                        if val.as_i64().is_some_and(|seq| seq > durable) {
                            *val = Value::Null;
                        }
                    } else {
                        cap_opened(val, durable);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    cap_opened(item, durable);
                }
            }
            _ => {}
        }
    }
    cap_opened(answer, durable);
    if let Some(map) = answer.as_object_mut() {
        for key in ["next", "last_event"] {
            if let Some(val) = map.get_mut(key)
                && let Some(seq) = val.as_i64()
                && seq > durable
            {
                *val = json!(durable);
            }
        }
    }
}

/// The newest event number `answer` hands out.
fn handed(answer: &Value) -> i64 {
    fn opened(v: &Value) -> i64 {
        match v {
            Value::Object(map) => map
                .iter()
                .map(|(k, v)| match (k.as_str(), v.as_i64()) {
                    ("opened_seq", Some(seq)) => seq,
                    _ => opened(v),
                })
                .max()
                .unwrap_or(0),
            Value::Array(items) => items.iter().map(opened).max().unwrap_or(0),
            _ => 0,
        }
    }
    let top = |k: &str| answer.get(k).and_then(Value::as_i64).unwrap_or(0);
    opened(answer).max(top("next")).max(top("last_event"))
}

fn answer(store: &Store, req: &Value) -> Result<Value> {
    check(req)?;
    let request_id = req.get("request_id").and_then(Value::as_str);
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    if !needs_answer_record(op) {
        return execute_read(store, req);
    }
    if let Some(id) = request_id {
        let digest = digest(req)?;
        let cutoff = now() - 7 * 86400;
        // Fast-path read-only lookup avoids reconcile/git work on replays.
        if let Some(cached) = lookup_request(&store.db, id, &digest, cutoff)? {
            return publish::after_replay(store, op, req, cached);
        }
        let queues = asked::queues(op);
        if queues && let Some(entry) = asked::lookup(&store.db, id, &digest)? {
            return entry_answer(store, entry, None);
        }
        // Phase 1: all reconcile/git work runs outside SQLite's write lock so
        // it can never invert lock order with `conflict::refresh`'s `refresh.lock`.
        let prepared = prepare_write(store, req)?;
        // Phase 2: atomic idempotency check + pure-SQLite state mutation + answer record.
        let outcome = match store.write(|db| {
            let cutoff = now() - 7 * 86400;
            db.execute("DELETE FROM requests WHERE time < ?1", [cutoff])?;
            if let Some(cached) = lookup_request(db, id, &digest, cutoff)? {
                return Ok(WriteOutcome::Cached(cached));
            }
            if queues && let Some(entry) = asked::lookup(db, id, &digest)? {
                return Ok(WriteOutcome::Cached(entry));
            }
            test_pause("request_checked");
            let (response, post, moved) = prepared.commit(store, db)?;
            failpoint("request_before_record");
            if queues {
                asked::note(db, id, &digest, &response)?;
            }
            // Kept as this request's answer only when it changed something
            // (or is `advance`, done before this write). One that changed
            // nothing is done again when sent again: by then the state may
            // let it (a cancel that found the request landing, which went
            // back in line since).
            if moved || matches!(prepared, PreparedWrite::Ready(_)) {
                db.execute(
                    "INSERT INTO requests(id, digest, response, time) VALUES(?1, ?2, ?3, ?4)",
                    params![id, digest, response.to_string(), now()],
                )?;
            }
            Ok(WriteOutcome::Fresh(response, post))
        }) {
            Ok(outcome) => outcome,
            Err(error) => {
                cleanup_failed_prepare(store, &prepared);
                return Err(error);
            }
        };
        // Phase 3: advisory conflict refresh / ref cleanup outside the write lock.
        match outcome {
            WriteOutcome::Cached(resp) if queues && resp.get("live").is_none() => {
                entry_answer(store, resp, None)
            }
            WriteOutcome::Cached(resp) => publish::after_replay(store, op, req, resp),
            WriteOutcome::Fresh(response, post) => finish_post(store, response, post),
        }
    } else {
        let prepared = prepare_write(store, req)?;
        let (response, post) = match prepared {
            PreparedWrite::Ready(value) => (value, Post::None),
            other => match store.write(|db| other.commit(store, db)) {
                Ok((answer, post, _)) => (answer, post),
                Err(error) => {
                    cleanup_failed_prepare(store, &other);
                    return Err(error);
                }
            },
        };
        finish_post(store, response, post)
    }
}

/// Remove a freshly created version ref if `commit_publish` rejected the write
/// (e.g. raced `closed`, `stale`, `invalid`), leaving no orphan ref behind.
fn cleanup_failed_prepare(store: &Store, prepared: &PreparedWrite) {
    if let PreparedWrite::Publish(prep) = prepared
        && prep.created_ref
    {
        store.git.delete_ref(&prep.version_ref);
    }
}

fn finish_post(store: &Store, response: Value, post: Post) -> Result<Value> {
    match post {
        Post::None => Ok(response),
        Post::EntryLive => entry_answer(store, response, None),
        Post::DeleteCandRefs(ids) => {
            for id in ids {
                queue::delete_cand_ref(store, id);
            }
            Ok(response)
        }
        Post::RefreshPublish { change, added, .. } => {
            publish::after_publish(store, &change, added);
            test_pause("publish_after_refresh");
            // The answer is the change as it is now, conflicts worked out:
            // read once more, after the refresh, so that what others did
            // meanwhile (closed it, asked to land it) is in it too.
            let mut fresh = publish::status(store, &change)?;
            fresh["added"] = json!(added);
            Ok(fresh)
        }
    }
}

/// A stable hash of the JSON value, with object keys normalized by serde_json
/// and the transport's request id removed, and `protocol` when it is the
/// first way, which is what a request that does not say is written for.
fn digest(req: &Value) -> Result<String> {
    let mut normalized = req.clone();
    if let Some(object) = normalized.as_object_mut() {
        object.remove("request_id");
        // Saying the first way and not saying are one request.
        if object.get("protocol").and_then(Value::as_i64) == Some(1) {
            object.remove("protocol");
        }
    }
    normalized.sort_all_objects();
    let text = normalized.to_string();
    let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
    hasher.update(text.as_bytes());
    hasher
        .try_finalize()
        .map(|id| id.to_string())
        .map_err(|error| Error::new("digest", error.to_string()))
}

/// Only write operations record idempotent answers under `request_id`.
/// Read-only and unknown operations skip the `requests` table.
fn needs_answer_record(op: &str) -> bool {
    matches!(
        op,
        "publish" | "close" | "enqueue" | "revert" | "cancel" | "retry" | "advance" | "set_main"
    )
}
