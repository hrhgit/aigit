//! The kernel's single entry: one JSON request in, one JSON answer out.
//!
//! Every command is a wrapper around this. Sending the same request to a
//! center on another machine is all a remote transport has to do.
use crate::conflict::{self, Latest};
use crate::error::{Error, Result, err};
use crate::store::{MAIN, Store, now};
use crate::{publish, queue};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

pub fn handle(store: &Store, req: &Value) -> Result<Value> {
    let text = |k: &str| req.get(k).and_then(Value::as_str);
    let need = |k: &str| text(k).ok_or_else(|| Error::new("usage", format!("请求缺少字段 {k}")));
    let int = |k: &str| req.get(k).and_then(Value::as_i64);
    let flag = |k: &str| req.get(k).and_then(Value::as_bool).unwrap_or(false);
    let op = need("op")?;

    // A request that carries an id is answered once; sending it again returns the first answer.
    let request_id = text("request_id");
    if let Some(id) = request_id {
        let seen: Option<String> = store
            .db
            .query_row("SELECT response FROM requests WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(response) = seen {
            return Ok(serde_json::from_str(&response)?);
        }
    }

    let response = match op {
        "main" => json!({"main": store.reconcile()?, "ref": MAIN, "branch": store.main_branch}),
        "publish" => publish::publish(
            store,
            need("change")?,
            need("commit")?,
            text("previous"),
            text("title"),
        )?,
        "close" => publish::close(store, need("change")?, text("reason").unwrap_or("closed"))?,
        "status" => {
            store.reconcile()?;
            publish::status(store, need("change")?)?
        }
        "changes" => publish::changes(store, flag("all"))?,
        "show" => publish::show(store, need("id")?)?,
        "events" => publish::events(
            store,
            int("since").unwrap_or(0),
            text("change"),
            int("limit").unwrap_or(1000),
        )?,
        "enqueue" => queue::enqueue(
            store,
            need("change")?,
            need("version")?,
            text("message").unwrap_or(""),
        )?,
        "revert" => queue::revert(
            store,
            text("landing"),
            text("change"),
            text("message").unwrap_or(""),
        )?,
        "cancel" => queue::cancel(
            store,
            int("entry").ok_or_else(|| Error::new("usage", "请求缺少字段 entry"))?,
        )?,
        "retry" => queue::retry(
            store,
            int("entry").ok_or_else(|| Error::new("usage", "请求缺少字段 entry"))?,
        )?,
        "queue" => queue::list(store, flag("all"))?,
        "entry" => {
            let id = int("entry").ok_or_else(|| Error::new("usage", "请求缺少字段 entry"))?;
            queue::entry_json(&store.db, id)?
                .ok_or_else(|| Error::new("not_found", format!("没有排队记录 {id}")))?
        }
        "merge" => merge(store, text("change"), need("tree")?, need("base")?)?,
        other => return err("usage", format!("不认识的请求：{other}")),
    };

    if let Some(id) = request_id {
        store.db.execute(
            "INSERT OR IGNORE INTO requests(id, response, time) VALUES(?1, ?2, ?3)",
            params![id, response.to_string(), now()],
        )?;
    }
    Ok(response)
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
