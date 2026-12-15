//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every request follows one pipeline in [`handle`]:
//! 1. Validate `protocol`, `op`, top-level keys, nested objects (`publish.dir`,
//!    `changes.events`, `who`, `expect`), `with` values, and all JSON types
//!    against `spec::REQUEST_SPECS` (`check`).
//! 2. Reconcile `refs/aigit/main` once at request start (running the opening
//!    `pass` if main moved, or always on `op: "queue"` unless locked/empty).
//! 3. Execute the op (for queue-locked ops, optionally followed by the single
//!    post-op `pass` and conflict refresh/catch-up after dropping `queue.lock`).
//! 4. Unless `on_disk: true` (read ops only), flush WAL to `MAX(events.seq)`
//!    whenever newer than `events_durable`.
//! 5. Attach any advisory conflict-refresh warnings under `"warnings"`.
mod dispatch;
pub(crate) mod expect;
mod spec;

pub(crate) use dispatch::{events_ask, kinds};

use crate::error::Result;
use crate::merges::MergeBatch;
use crate::platform::LockGuard;
use crate::queue;
use crate::store::Store;
use dispatch::{execute_locked, execute_unlocked};
use serde_json::{Value, json};
use spec::RequestSpec;

/// Which way of writing requests this center reads: only this version.
pub const PROTOCOL: i64 = 2;

/// Outcome of a write op executed under `queue.lock`.
pub(crate) enum LockedOutcome {
    /// Reply is already final; no post-op `pass` needed.
    Done(Value),
    /// Run the single post-op `pass` (`"pass_at"`), then build the reply.
    PostPass(PostPassReply),
}

/// How to build the reply after the single post-op `pass` finishes.
pub(crate) enum PostPassReply {
    Value(Value),
    Entry(i64),
    Advance {
        from: String,
        advanced: bool,
        merged: bool,
    },
}

/// What can be told of a request before anything is done for it: protocol
/// version, known `op`, recognized parameters, nested objects, `with` values,
/// and all parameter JSON types.
pub fn check(req: &Value) -> Result<()> {
    spec::check_req(req).map(|_| ())
}

/// One request, answered.
pub fn handle(store: &Store, req: &Value) -> Result<Value> {
    let spec = spec::check_req(req)?;
    let on_disk = !spec.is_write && wants_on_disk(req);
    let res = if spec.queue_lock {
        run_locked(store, spec, req).map(|v| (v, false))
    } else {
        run_unlocked(store, spec, req, on_disk)
    };
    let warnings = store.take_refresh_errors();
    let (mut answer, already_durable) = res?;
    if !on_disk && !already_durable {
        store.ensure_events_durable()?;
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

fn run_unlocked(
    store: &Store,
    spec: &RequestSpec,
    req: &Value,
    on_disk: bool,
) -> Result<(Value, bool)> {
    let (main, queue_empty) = store.opening_reconcile_unlocked(spec.op == "queue")?;
    execute_unlocked(store, spec.op, req, &main, queue_empty, on_disk)
}

fn run_locked(store: &Store, spec: &RequestSpec, req: &Value) -> Result<Value> {
    let prepared = if spec.op == "advance" {
        crate::advance::prepare_shared(store, req)?
    } else {
        None
    };
    let mut merge_batch = if spec.op == "enqueue" {
        queue::prepare_land_merge(store, req)
    } else {
        MergeBatch::default()
    };
    let lock = LockGuard::take(&store.dir.join("queue.lock"))?;
    let defer = store.defer_wal_checkpoint()?;
    let (mut cur_main, mut main_moved) = store.opening_reconcile_locked(&mut merge_batch)?;
    let res = execute_locked(
        store,
        spec.op,
        req,
        &mut cur_main,
        &mut main_moved,
        prepared,
    );
    let outcome = match res {
        Ok(outcome) => outcome,
        Err(error) => {
            drop(defer);
            drop(lock);
            if merge_batch.has_pending() {
                let _ = store.write(|db| merge_batch.flush(db));
            }
            store.finish_conflicts(cur_main, main_moved)?;
            return Err(error);
        }
    };
    let reply = match outcome {
        LockedOutcome::Done(value) => Ok(value),
        LockedOutcome::PostPass(how) => {
            // Single post-op pass call site (`"pass_at"` failpoints).
            match queue::pass_locked(store, &cur_main, "pass_at", &mut merge_batch, true) {
                Ok((final_main, p_moved)) => {
                    cur_main = final_main;
                    main_moved |= p_moved;
                    match how {
                        PostPassReply::Value(value) => Ok(value),
                        PostPassReply::Entry(id) => queue::read_entry(store, id),
                        PostPassReply::Advance {
                            from,
                            advanced,
                            merged,
                        } => Ok(json!({
                            "main": cur_main,
                            "from": from,
                            "advanced": advanced,
                            "merged": merged,
                        })),
                    }
                }
                Err(error) => Err(error),
            }
        }
    };
    drop(defer);
    drop(lock);
    if merge_batch.has_pending() {
        let _ = store.write(|db| merge_batch.flush(db));
    }
    store.finish_conflicts(cur_main, main_moved)?;
    reply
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
