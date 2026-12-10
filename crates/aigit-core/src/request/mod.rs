//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
mod dispatch;
pub(crate) mod expect;

pub(crate) use dispatch::{events_ask, kinds};

use crate::error::{Error, Result, err};
use crate::store::{Store, test_pause};
use crate::{publish, queue, rollback};
use dispatch::{execute_read, prepare_write};
use rusqlite::Connection;
use serde_json::{Value, json};

/// Which way of writing requests this center reads: only this version.
/// A request says which it is written for in `protocol`; a request that does
/// not say is written for 1, the first, and is refused here.
pub const PROTOCOL: i64 = 2;

/// The way `req` is written, if this center reads it.
fn protocol(req: &Value) -> Result<i64> {
    let written = match req.get("protocol") {
        None => 1,
        // A whole number too big to hold is a newer way all the same.
        Some(v) if v.is_i64() || v.is_u64() => v.as_i64().unwrap_or(i64::MAX),
        Some(_) => return err("usage", "请求的 protocol 要是整数"),
    };
    if written != PROTOCOL {
        let said = req.get("protocol").cloned().unwrap_or_else(|| json!(1));
        let text = format!(
            "这个请求是按第 {said} 版的格式写的，这个中心只认第 {PROTOCOL} 版：升级中心的 aigit，或者按第 {PROTOCOL} 版写"
        );
        let data = json!({"protocol": said, "oldest": PROTOCOL, "newest": PROTOCOL});
        return Err(Error::new("protocol", text).with(data));
    }
    Ok(written)
}

/// What can be told of a request before anything is done for it: whether
/// this center reads the way it is written, and that it does not carry the
/// removed `request_id` field. Refused here, it has done nothing, not even
/// what a command does first.
pub fn check(req: &Value) -> Result<()> {
    protocol(req)?;
    if req.get("request_id").is_some() {
        return err("usage", "不再支持 request_id");
    }
    Ok(())
}

enum Post {
    None,
    DeleteCandRefs(Vec<i64>),
    RefreshPublish { change: String, added: bool },
}

pub(super) enum PreparedWrite {
    Publish(Box<publish::PreparedPublish>),
    Close {
        change: String,
        reason: String,
        expect_not_queued: bool,
    },
    Enqueue {
        change: String,
        version: String,
        message: String,
        files: i64,
    },
    Rollback(rollback::PreparedRollback),
    Revert(queue::PreparedRevert),
    Cancel {
        id: i64,
    },
    Retry {
        id: i64,
    },
    /// Done while preparing (`advance` moves main itself): only the answer is left.
    Ready(Value),
}

impl PreparedWrite {
    /// Inside the write: what it answers and what is left to do after it.
    fn commit(&self, store: &Store, db: &Connection) -> Result<(Value, Post)> {
        let newest = || -> Result<i64> {
            Ok(db.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?)
        };
        let before = newest()?;
        let (answer, post) = self.commit_in(db)?;
        let moved = newest()? > before;
        // What a write answers is on the disk before it is told: a queue
        // number handed out, a request said to be canceled. One that moved
        // nothing has nothing of its own to hand out (`cancel` of one already
        // landing) and waits on no disk.
        if moved && !matches!(self, PreparedWrite::Publish(_)) {
            store.hand_out(db)?;
        }
        Ok((answer, post))
    }

    fn commit_in(&self, db: &Connection) -> Result<(Value, Post)> {
        match self {
            PreparedWrite::Publish(prep) => {
                let added = publish::commit_publish(db, prep)?;
                Ok((
                    Value::Null,
                    Post::RefreshPublish {
                        change: prep.change.clone(),
                        added,
                    },
                ))
            }
            PreparedWrite::Close {
                change,
                reason,
                expect_not_queued,
            } => {
                let canceled = publish::commit_close(db, change, reason, *expect_not_queued)?;
                let out = publish::one_change_in(db, change, &publish::With::status_like())?;
                let post = if canceled.is_empty() {
                    Post::None
                } else {
                    Post::DeleteCandRefs(canceled)
                };
                Ok((out, post))
            }
            PreparedWrite::Enqueue {
                change,
                version,
                message,
                files,
            } => {
                let asked = queue::Asked {
                    message,
                    files: *files,
                };
                let id = queue::commit_enqueue(db, change, version, asked)?;
                let out = queue::entry_json(db, id)?
                    .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))?;
                Ok((out, Post::None))
            }
            PreparedWrite::Rollback(prep) => {
                let id = rollback::commit_enqueue(db, prep)?;
                let out = queue::entry_json(db, id)?
                    .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))?;
                Ok((out, Post::None))
            }
            PreparedWrite::Revert(prep) => {
                let id = queue::commit_revert(db, prep)?;
                let out = queue::entry_json(db, id)?
                    .ok_or_else(|| Error::new("db", "刚写入的排队记录不见了"))?;
                Ok((out, Post::None))
            }
            PreparedWrite::Cancel { id } => {
                let (out, moved) = queue::commit_cancel(db, *id)?;
                let post = if moved {
                    Post::DeleteCandRefs(vec![*id])
                } else {
                    Post::None
                };
                Ok((out, post))
            }
            PreparedWrite::Retry { id } => {
                let out = queue::commit_retry(db, *id)?;
                Ok((out, Post::None))
            }
            PreparedWrite::Ready(value) => Ok((value.clone(), Post::None)),
        }
    }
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
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    if !is_write_op(op) {
        return execute_read(store, req);
    }
    // Phase 1: all reconcile/git work runs outside SQLite's write lock so
    // it can never invert lock order with `conflict::refresh`'s `refresh.lock`.
    let prepared = prepare_write(store, req)?;
    // Phase 2: pure-SQLite state mutation.
    let (response, post) = match prepared {
        PreparedWrite::Ready(value) => (value, Post::None),
        other => match store.write(|db| other.commit(store, db)) {
            Ok(done) => done,
            Err(error) => {
                cleanup_failed_prepare(store, &other);
                return Err(error);
            }
        },
    };
    // Phase 3: advisory conflict refresh / ref cleanup outside the write lock.
    finish_post(store, response, post)
}

/// Remove a freshly created version ref if `commit_publish` rejected the write
/// (e.g. raced `closed`, `changed`, `invalid`), leaving no orphan ref behind.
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
        Post::DeleteCandRefs(ids) => {
            for id in ids {
                queue::delete_cand_ref(store, id);
            }
            Ok(response)
        }
        Post::RefreshPublish { change, added } => {
            publish::after_publish(store, &change, added);
            test_pause("publish_after_refresh");
            // The answer is the change as it is now, conflicts worked out:
            // read once more, after the refresh, so that what others did
            // meanwhile (closed it, asked to land it) is in it too.
            let mut fresh =
                publish::one_change_in(&store.db, &change, &publish::With::status_like())?;
            fresh["added"] = json!(added);
            Ok(fresh)
        }
    }
}

/// Write operations go through `prepare_write` -> `store.write` -> `finish_post`.
fn is_write_op(op: &str) -> bool {
    matches!(
        op,
        "publish" | "close" | "enqueue" | "revert" | "cancel" | "retry" | "advance"
    )
}
