//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
mod dispatch;
pub(crate) mod expect;

pub(crate) use dispatch::{events_ask, kinds};

use crate::error::{Error, Result, err};
use crate::store::{Store, test_pause};
use crate::{publish, queue};
use dispatch::{execute_read, prepare_write};
use rusqlite::Connection;
use serde_json::{Value, json};

/// Which way of writing requests this center reads: only this version.
pub const PROTOCOL: i64 = 2;

/// The way `req` is written, if this center reads it.
fn protocol(req: &Value) -> Result<i64> {
    let written = match req.get("protocol") {
        None => 1,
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
/// removed `request_id` field.
pub fn check(req: &Value) -> Result<()> {
    protocol(req)?;
    if req.get("request_id").is_some() {
        return err("usage", "不再支持 request_id");
    }
    Ok(())
}

enum Post {
    None,
    RefreshPublish { change: String, added: bool },
}

pub(super) enum PreparedWrite {
    Publish(Box<publish::PreparedPublish>),
    /// Done inside `prepare_write` (queue writes and `advance` manage their own
    /// `queue.lock`, passes, and durability).
    Ready(Value),
}

impl PreparedWrite {
    fn commit(&self, db: &Connection) -> Result<(Value, Post)> {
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
            PreparedWrite::Ready(value) => Ok((value.clone(), Post::None)),
        }
    }
}

/// Whether `request::handle` still needs to flush `events_durable` for the response.
#[derive(Clone, Copy)]
pub(super) enum Durable {
    /// Already satisfied (or `on_disk: true` already applied).
    Done,
    /// Caller has not checked `events_durable` yet.
    Check,
    /// Caller already observed `events_durable < seq` in the read snapshot.
    Flush(i64),
}

/// One request, answered. Every event number in the answer (`next`,
/// `last_event`, `seq`, any `opened_seq`) is on the disk before it leaves
/// unless `on_disk: true` asks to cap sequence numbers to `events_durable`
/// instead. Advisory non-blocking failures (such as conflict refresh errors)
/// are drained per request and attached under `warnings` when non-empty.
pub fn handle(store: &Store, req: &Value) -> Result<Value> {
    let on_disk = wants_on_disk(req);
    let res = answer(store, req, on_disk);
    let warnings = store.take_refresh_errors();
    let (mut answer, durable) = res?;
    match durable {
        Durable::Done => {}
        Durable::Check => {
            if on_disk {
                cap_on_disk(&mut answer, store.durable_events()?);
            } else {
                store.durable_to(handed(&answer))?;
            }
        }
        Durable::Flush(seq) => {
            store.flush_durable_to(seq)?;
        }
    }
    if !warnings.is_empty()
        && let Some(map) = answer.as_object_mut()
    {
        let list: Vec<Value> = warnings
            .into_iter()
            .map(|e| json!(format!("没能重算冲突：{}", e.message)))
            .collect();
        map.insert("warnings".into(), Value::Array(list));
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
/// caller requested `on_disk: true`.
pub(crate) fn cap_on_disk(answer: &mut Value, durable: i64) {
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
    opened(answer)
        .max(top("next"))
        .max(top("last_event"))
        .max(top("seq"))
}

fn answer(store: &Store, req: &Value, on_disk: bool) -> Result<(Value, Durable)> {
    check(req)?;
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    if !is_write_op(op) {
        return execute_read(store, req, on_disk);
    }
    let prepared = prepare_write(store, req)?;
    let (response, post) = match prepared {
        PreparedWrite::Ready(value) => (value, Post::None),
        other => match store.write(|db| other.commit(db)) {
            Ok(done) => done,
            Err(error) => {
                cleanup_failed_prepare(store, &other);
                return Err(error);
            }
        },
    };
    Ok((finish_post(store, response, post)?, Durable::Check))
}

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
        Post::RefreshPublish { change, added } => {
            publish::after_publish(store, &change, added);
            test_pause("publish_after_refresh");
            let required = queue::required_checks(store)?;
            let mut fresh = publish::one_change_in(
                &store.db,
                &change,
                &publish::With::status_like(),
                &required,
            )?;
            fresh["added"] = json!(added);
            Ok(fresh)
        }
    }
}

/// Write operations go through `prepare_write`.
fn is_write_op(op: &str) -> bool {
    matches!(
        op,
        "publish" | "close" | "enqueue" | "cancel" | "verdict" | "advance" | "connect"
    )
}
