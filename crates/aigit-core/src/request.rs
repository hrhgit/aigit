//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::names::Who;
use crate::store::{MAIN, Store, failpoint, now, one, row, test_pause};
use crate::{publish, queue, rollback};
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
    DeleteCandRefs(Vec<i64>),
    RefreshPublish {
        change: String,
        commit: String,
        added: bool,
    },
}

enum PreparedWrite {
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
        id: i64,
    },
    Retry {
        id: i64,
    },
    /// Done while preparing (`merge` reads, `advance` moves main itself):
    /// only the answer is left to keep.
    Ready(Value),
}

impl PreparedWrite {
    fn commit(&self, store: &Store, db: &Connection) -> Result<(Value, Post)> {
        let answer = self.commit_in(db)?;
        // What the queue answers is on the disk before it is told. Closing
        // a change cancels its requests: the same.
        if matches!(
            self,
            PreparedWrite::Close { .. }
                | PreparedWrite::Enqueue { .. }
                | PreparedWrite::Rollback(_)
                | PreparedWrite::Revert(_)
                | PreparedWrite::Cancel { .. }
                | PreparedWrite::Retry { .. }
        ) {
            store.hand_out(db)?;
        }
        Ok(answer)
    }

    fn commit_in(&self, db: &Connection) -> Result<(Value, Post)> {
        match self {
            PreparedWrite::Publish(prep) => {
                let added = publish::commit_publish(db, prep)?;
                let mut out =
                    publish::status_in(db, &prep.change, &prep.machine, &prep.merge_rules)?;
                out["added"] = json!(added);
                Ok((
                    out,
                    Post::RefreshPublish {
                        change: prep.change.clone(),
                        commit: prep.commit.clone(),
                        added,
                    },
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
                Ok((out, post))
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

enum WriteOutcome {
    Cached(Value),
    Fresh(Value, Post),
}

pub fn handle(store: &Store, req: &Value) -> Result<Value> {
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
            return publish::after_replay(store, op, req, id, cached);
        }
        // Phase 1: all reconcile/git work runs outside SQLite's write lock so
        // it can never invert lock order with `conflict::refresh`'s `refresh.lock`.
        let prepared = prepare_write(store, req)?;
        // Phase 2: atomic idempotency check + pure-SQLite state mutation + answer record.
        let outcome = store.write(|db| {
            let cutoff = now() - 7 * 86400;
            db.execute("DELETE FROM requests WHERE time < ?1", [cutoff])?;
            if let Some(cached) = lookup_request(db, id, &digest, cutoff)? {
                return Ok(WriteOutcome::Cached(cached));
            }
            test_pause("request_checked");
            let (response, post) = prepared.commit(store, db)?;
            failpoint("request_before_record");
            db.execute(
                "INSERT INTO requests(id, digest, response, time) VALUES(?1, ?2, ?3, ?4)",
                params![id, digest, response.to_string(), now()],
            )?;
            Ok(WriteOutcome::Fresh(response, post))
        })?;
        // Phase 3: advisory conflict refresh / ref cleanup outside the write lock.
        match outcome {
            WriteOutcome::Cached(resp) => publish::after_replay(store, op, req, id, resp),
            WriteOutcome::Fresh(response, post) => finish_post(store, response, post, Some(id)),
        }
    } else {
        let prepared = prepare_write(store, req)?;
        let (response, post) = match prepared {
            PreparedWrite::Ready(value) => (value, Post::None),
            other => store.write(|db| other.commit(store, db))?,
        };
        finish_post(store, response, post, None)
    }
}

fn finish_post(
    store: &Store,
    response: Value,
    post: Post,
    request_id: Option<&str>,
) -> Result<Value> {
    match post {
        Post::None => Ok(response),
        Post::DeleteCandRefs(ids) => {
            for id in ids {
                queue::delete_cand_ref(store, id);
            }
            Ok(response)
        }
        Post::RefreshPublish {
            change,
            commit,
            added,
        } => {
            if !publish::after_publish(store, &change, added) {
                return Ok(response);
            }
            test_pause("publish_after_refresh");
            let mut updated = response;
            let fill = |db: &Connection, resp: &mut Value| -> Result<bool> {
                let state = one::<String>(db, "SELECT state FROM changes WHERE id=?1", [&change])?;
                let latest = conflict::latest(db, &change)?;
                if state.as_deref() != Some("open") || !latest.is_some_and(|l| l.version == commit)
                {
                    return Ok(false);
                }
                resp["conflicts"] = json!(publish::conflicts_of(db, &change)?);
                Ok(true)
            };
            if let Some(id) = request_id {
                let mut candidate = updated.clone();
                if store
                    .write(|db| {
                        if !fill(db, &mut candidate)? {
                            return Ok(false);
                        }
                        db.execute(
                            "UPDATE requests SET response=?2 WHERE id=?1",
                            params![id, candidate.to_string()],
                        )?;
                        Ok(true)
                    })
                    .unwrap_or(false)
                {
                    updated = candidate;
                }
            } else {
                let _ = fill(&store.db, &mut updated);
            }
            Ok(updated)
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

/// Read-only commands do not save answers. Their results may naturally change
/// between calls, and callers do not need them to be replayed.
fn needs_answer_record(op: &str) -> bool {
    !reads(op)
}

/// Whether `op` only reads: it changes nothing and leaves no events.
pub fn reads(op: &str) -> bool {
    matches!(
        op,
        "status" | "show" | "latest" | "events" | "queue" | "entry" | "main" | "changes"
    )
}

fn execute_read(store: &Store, req: &Value) -> Result<Value> {
    let missing = |k: &str| Error::new("usage", format!("请求缺少字段 {k}"));
    let text = |k: &str| req.get(k).and_then(Value::as_str);
    let need = |k: &str| text(k).ok_or_else(|| missing(k));
    let int = |k: &str| req.get(k).and_then(Value::as_i64);
    let entry = || int("entry").ok_or_else(|| missing("entry"));
    let flag = |k: &str| req.get(k).and_then(Value::as_bool).unwrap_or(false);
    let op = need("op")?;

    match op {
        "main" => {
            let main = store.reconcile()?;
            // The newest event, on the disk before it is told: a reader
            // starts counting from it (`events` with `since`).
            let last_event = publish::last_event(store)?;
            store.durable_to(last_event)?;
            Ok(json!({
                "main": main,
                "ref": MAIN,
                "branch": store.main_branch,
                "machine": store.machine_id()?,
                "merge_rules": store.merge_rules_fingerprint()?,
                "last_event": last_event,
                "lands": queue::lands_here(store),
            }))
        }
        "status" => {
            store.reconcile()?;
            publish::status(store, need("change")?)
        }
        "changes" => {
            store.reconcile()?;
            publish::changes(store, flag("all"))
        }
        "show" => {
            store.reconcile()?;
            publish::show(store, need("id")?)
        }
        "latest" => {
            store.reconcile()?;
            publish::latest(store, &publish::LatestAsk::of(req)?)
        }
        "events" => {
            let only = kinds(req, "kinds")?;
            let skip = kinds(req, "exclude")?;
            let only: Vec<&str> = only.iter().map(String::as_str).collect();
            let skip: Vec<&str> = skip.iter().map(String::as_str).collect();
            publish::events(
                store,
                int("since").unwrap_or(0),
                text("change"),
                int("limit").unwrap_or(1000),
                flag("on_disk"),
                publish::Kinds {
                    only: &only,
                    skip: &skip,
                },
            )
        }
        "queue" => queue::list(store, flag("all")),
        "entry" => queue::entry(store, entry()?),
        other => err("usage", format!("不认识的请求：{other}")),
    }
}

fn prepare_write(store: &Store, req: &Value) -> Result<PreparedWrite> {
    let missing = |k: &str| Error::new("usage", format!("请求缺少字段 {k}"));
    let text = |k: &str| req.get(k).and_then(Value::as_str);
    let need = |k: &str| text(k).ok_or_else(|| missing(k));
    let int = |k: &str| req.get(k).and_then(Value::as_i64);
    let entry = || int("entry").ok_or_else(|| missing("entry"));
    let flag = |k: &str| req.get(k).and_then(Value::as_bool).unwrap_or(false);
    let op = need("op")?;

    match op {
        "publish" => Ok(PreparedWrite::Publish(Box::new(publish::prepare_publish(
            store,
            need("change")?,
            need("commit")?,
            text("previous"),
            text("title"),
            origin(req)?,
        )?))),
        "close" => {
            let change = need("change")?;
            // Its requests are canceled the one way requests are: the plugin
            // that holds one is asked first (`queue/cancel.rs`). One that
            // closes only when nothing is in line cancels nothing.
            if !flag("unless_queued") {
                queue::ask_holders(store, &queue::unstarted_of(&store.db, change)?)?;
            }
            close(store, req, change)
        }
        "enqueue" => {
            let change = need("change")?.to_string();
            let version = need("version")?.to_string();
            let message = text("message").unwrap_or("").to_string();
            let files = files(req)?;
            store.reconcile()?;
            Ok(PreparedWrite::Enqueue {
                change,
                version,
                message,
                files,
                request_id: text("request_id").map(str::to_string),
            })
        }
        // Main put back to a commit: one request for everything after it.
        "revert" if req.get("to").is_some_and(|to| !to.is_null()) => {
            let to = text("to").ok_or_else(|| Error::new("usage", "字段 to 要写一个提交"))?;
            let upto = match req.get("upto") {
                None | Some(Value::Null) => None,
                Some(_) => Some(text("upto").ok_or_else(|| missing("upto"))?),
            };
            let ask = rollback::RollbackAsk {
                upto,
                message: text("message").unwrap_or(""),
                who: opt_who(req)?,
                request_id: text("request_id"),
            };
            Ok(PreparedWrite::Rollback(rollback::prepare_enqueue(
                store, to, ask,
            )?))
        }
        "revert" => {
            let who = opt_who(req)?;
            Ok(PreparedWrite::Revert(queue::prepare_revert(
                store,
                text("landing"),
                text("change"),
                text("message").unwrap_or(""),
                who,
                text("request_id"),
            )?))
        }
        "cancel" => {
            let id = entry()?;
            queue::ask_holders(store, &[id])?;
            Ok(PreparedWrite::Cancel { id })
        }
        "retry" => Ok(PreparedWrite::Retry { id: entry()? }),
        "advance" => {
            let who = opt_who(req)?;
            let ask = crate::advance::Ask {
                commit: need("commit")?,
                base: text("base"),
                merge: flag("merge"),
                landings: flag("landings"),
                message: text("message"),
                who,
            };
            Ok(PreparedWrite::Ready(crate::advance::advance(store, &ask)?))
        }
        "merge" => Ok(PreparedWrite::Ready(merge(
            store,
            text("change"),
            need("tree")?,
            need("base")?,
        )?)),
        other => err("usage", format!("不认识的请求：{other}")),
    }
}

fn close(store: &Store, req: &Value, change: &str) -> Result<PreparedWrite> {
    let text = |k: &str| req.get(k).and_then(Value::as_str);
    Ok(PreparedWrite::Close {
        change: change.to_string(),
        reason: text("reason").unwrap_or("closed").to_string(),
        unless_queued: req.get("unless_queued").and_then(Value::as_bool) == Some(true),
        machine: store.machine_id()?,
        merge_rules: store.merge_rules_fingerprint()?,
    })
}

fn opt_who(req: &Value) -> Result<Option<Who>> {
    match req.get("who") {
        None => Ok(None),
        Some(v) => Who::from_request(v),
    }
}

/// A list of event kinds under `key` (`kinds`, `exclude`): strings, or
/// nothing.
fn kinds(req: &Value, key: &str) -> Result<Vec<String>> {
    let bad = || err("usage", format!("请求的 {key} 要是字符串列表"));
    match req.get(key) {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                let Some(s) = v.as_str() else {
                    return bad();
                };
                out.push(s.to_string());
            }
            Ok(out)
        }
        Some(_) => bad(),
    }
}

/// How many of the files a landing changes its first line names
/// (`enqueue`'s `files`): a whole number, 0 or none for none.
fn files(req: &Value) -> Result<i64> {
    match req.get("files") {
        None | Some(Value::Null) => Ok(0),
        Some(n) => match n.as_i64() {
            Some(n) if n >= 0 => Ok(n),
            _ => err("usage", "请求的 files 要是不小于 0 的整数"),
        },
    }
}

/// Where a version is sent from (`publish`'s `dir`): an object, kept as
/// written, or nothing.
fn origin(req: &Value) -> Result<Option<&Value>> {
    match req.get("dir") {
        None | Some(Value::Null) => Ok(None),
        Some(dir) if dir.is_object() => Ok(Some(dir)),
        Some(_) => err("usage", "请求的 dir 要是一个 JSON 对象"),
    }
}

/// Merge a work directory's current tree with main, by the same rule the queue uses.
fn merge(store: &Store, change: Option<&str>, tree: &str, base: &str) -> Result<Value> {
    let main = store.reconcile()?;
    let main_tree = store.git.tree_of(&main)?;
    let base_tree = match change {
        // The tree is newer than every recorded version of the change.
        Some(change) => conflict::effective_base(
            store,
            &Latest {
                change: change.to_string(),
                version: String::new(),
                seq: i64::MAX,
                tree: tree.to_string(),
                base: base.to_string(),
            },
        )?,
        None => store.git.tree_of(base)?,
    };
    let merged = store.merge3(&base_tree, tree, &main_tree)?;
    Ok(json!({
        "main": main, "main_tree": main_tree, "base_tree": base_tree,
        "tree": merged.tree, "conflicts": merged.conflicts,
    }))
}
