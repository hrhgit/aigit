//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::store::{MAIN, Store, ensure_request_digest, failpoint, now, test_pause};
use crate::{publish, queue};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub fn handle(store: &Store, req: &Value) -> Result<Value> {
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
/// and the transport's request id removed.
fn digest(req: &Value) -> Result<String> {
    let mut normalized = req.clone();
    if let Some(object) = normalized.as_object_mut() {
        object.remove("request_id");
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
        ),
        "close" => publish::close(store, need("change")?, text("reason").unwrap_or("closed")),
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
