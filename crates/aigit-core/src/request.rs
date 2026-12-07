//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::store::{MAIN, Store, ensure_request_digest, failpoint, now, test_pause};
use crate::{publish, queue, rollback};
use rusqlite::{Connection, OptionalExtension, params};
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
        return Err(Error::new(
            "protocol",
            format!(
                "这个请求是按第 {said} 版的格式写的，这个中心只认第 1 到第 {PROTOCOL} 版：升级中心的 aigit，或者按第 {PROTOCOL} 版写"
            ),
        )
        .with(json!({"protocol": said, "oldest": 1, "newest": PROTOCOL})));
    }
    Ok(written)
}

/// What can be told of a request before anything is done for it: whether
/// this center reads the way it is written, and that its id is a string.
/// Refused here, it has done nothing, not even what a command does first.
pub fn check(req: &Value) -> Result<()> {
    protocol(req)?;
    if req
        .get("request_id")
        .is_some_and(|id| !id.is_string() && !id.is_null())
    {
        return err("usage", "请求的 request_id 要是字符串");
    }
    Ok(())
}

pub fn handle(store: &Store, req: &Value) -> Result<Value> {
    check(req)?;
    let request_id = req.get("request_id").and_then(Value::as_str);
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    if let Some(id) = request_id.filter(|_| needs_answer_record(op)) {
        let digest = digest(req)?;
        ensure_request_digest(&store.db)?;
        let answer = |db: &Connection| {
            db.execute("DELETE FROM requests WHERE time < ?1", [now() - 7 * 86400])?;
            let seen: Option<(String, String)> = db
                .query_row(
                    "SELECT digest, response FROM requests WHERE id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((previous, response)) = seen {
                // Old rows have no original content to compare against.
                if previous.is_empty() {
                    return Err(Error::new(
                        "request_unknown",
                        format!("旧记录没有保存请求号 {id} 的内容，无法核对"),
                    ));
                }
                if previous != digest {
                    return Err(Error::new(
                        "request_reused",
                        format!("请求号 {id} 已用于内容不同的请求"),
                    ));
                }
                return Ok(serde_json::from_str(&response)?);
            }
            test_pause("request_checked");
            let response = execute(store, req)?;
            failpoint("request_before_record");
            db.execute(
                "INSERT INTO requests(id, digest, response, time) VALUES(?1, ?2, ?3, ?4)",
                params![id, digest, response.to_string(), now()],
            )?;
            Ok(response)
        };
        // The version ref and merge objects can be written again: they are
        // named by content. All database effects roll back with the answer.
        store.write(answer)
    } else {
        execute(store, req)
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
    !matches!(
        op,
        "status" | "show" | "events" | "queue" | "entry" | "main" | "changes"
    )
}

fn execute(store: &Store, req: &Value) -> Result<Value> {
    let text = |k: &str| req.get(k).and_then(Value::as_str);
    let need = |k: &str| text(k).ok_or_else(|| Error::new("usage", format!("请求缺少字段 {k}")));
    let int = |k: &str| req.get(k).and_then(Value::as_i64);
    let flag = |k: &str| req.get(k).and_then(Value::as_bool).unwrap_or(false);
    let op = need("op")?;

    match op {
        "main" => Ok(json!({"main": store.reconcile()?, "ref": MAIN, "branch": store.main_branch})),
        "publish" => publish::publish(
            store,
            need("change")?,
            need("commit")?,
            text("previous"),
            text("title"),
            origin(req)?,
        ),
        "close" => publish::close(
            store,
            need("change")?,
            text("reason").unwrap_or("closed"),
            flag("unless_queued"),
        ),
        "status" => {
            store.reconcile()?;
            publish::status(store, need("change")?)
        }
        "changes" => publish::changes(store, flag("all")),
        "show" => publish::show(store, need("id")?),
        "events" => publish::events(
            store,
            int("since").unwrap_or(0),
            text("change"),
            int("limit").unwrap_or(1000),
        ),
        "enqueue" => queue::enqueue(
            store,
            need("change")?,
            need("version")?,
            text("message").unwrap_or(""),
        ),
        // Main put back to a commit: one request for everything after it.
        "revert" if req.get("to").is_some_and(|to| !to.is_null()) => rollback::enqueue(
            store,
            text("to").ok_or_else(|| Error::new("usage", "字段 to 要写一个提交"))?,
            text("message").unwrap_or(""),
        ),
        "revert" => queue::revert(
            store,
            text("landing"),
            text("change"),
            text("message").unwrap_or(""),
        ),
        "cancel" => queue::cancel(
            store,
            int("entry").ok_or_else(|| Error::new("usage", "请求缺少字段 entry"))?,
        ),
        "retry" => queue::retry(
            store,
            int("entry").ok_or_else(|| Error::new("usage", "请求缺少字段 entry"))?,
        ),
        "queue" => queue::list(store, flag("all")),
        "entry" => {
            let id = int("entry").ok_or_else(|| Error::new("usage", "请求缺少字段 entry"))?;
            queue::entry_json(&store.db, id)?
                .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))
        }
        "merge" => merge(store, text("change"), need("tree")?, need("base")?),
        other => err("usage", format!("不认识的请求：{other}")),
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
