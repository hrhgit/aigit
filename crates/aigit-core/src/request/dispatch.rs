//! Read and write operation parsing and dispatch for JSON kernel requests.
use super::PreparedWrite;
use crate::error::{Error, Result, err};
use crate::names::Who;
use crate::store::{MAIN, Store};
use crate::{events, merges, publish, queue, rollback};
use serde_json::{Value, json};

struct Args<'a>(&'a Value);

impl<'a> Args<'a> {
    fn missing(k: &str) -> Error {
        Error::new("usage", format!("请求缺少字段 {k}"))
    }
    fn text(&self, k: &str) -> Option<&'a str> {
        self.0.get(k).and_then(Value::as_str)
    }
    fn need(&self, k: &str) -> Result<&'a str> {
        self.text(k).ok_or_else(|| Self::missing(k))
    }
    fn int(&self, k: &str) -> Option<i64> {
        self.0.get(k).and_then(Value::as_i64)
    }
    fn entry(&self) -> Result<i64> {
        self.int("entry").ok_or_else(|| Self::missing("entry"))
    }
    fn flag(&self, k: &str) -> bool {
        self.0.get(k).and_then(Value::as_bool).unwrap_or(false)
    }
}

pub(super) fn execute_read(store: &Store, req: &Value) -> Result<Value> {
    let a = Args(req);
    let op = a.need("op")?;

    match op {
        "main" => {
            let main = store.reconcile()?;
            // The newest event, on the disk before it is told: a reader
            // starts counting from it (`events` with `since`).
            let last_event = events::last_event(store)?;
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
            publish::status(store, a.need("change")?)
        }
        "changes" => {
            store.reconcile()?;
            publish::changes(store, a.flag("all"))
        }
        "show" => {
            store.reconcile()?;
            publish::show(store, a.need("id")?)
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
            events::events(
                store,
                a.int("since").unwrap_or(0),
                a.text("change"),
                a.int("limit").unwrap_or(1000),
                a.flag("on_disk"),
                events::Kinds {
                    only: &only,
                    skip: &skip,
                },
            )
        }
        "queue" => queue::list(store, a.flag("all")),
        "entry" => queue::entry(store, a.entry()?),
        "merge" => merge(store, a.text("change"), a.need("tree")?, a.need("base")?),
        other => err("usage", format!("不认识的请求：{other}")),
    }
}

pub(super) fn prepare_write(store: &Store, req: &Value) -> Result<PreparedWrite> {
    let a = Args(req);
    let op = a.need("op")?;

    match op {
        "publish" => Ok(PreparedWrite::Publish(Box::new(publish::prepare_publish(
            store,
            a.need("change")?,
            a.need("commit")?,
            a.text("previous"),
            a.text("title"),
            origin(req)?,
        )?))),
        "close" => {
            let change = a.need("change")?;
            // Its requests are canceled the one way requests are: the plugin
            // that holds one is asked first (`queue/cancel.rs`). One that
            // closes only when nothing is in line cancels nothing.
            if !a.flag("unless_queued") {
                queue::ask_holders(store, &queue::unstarted_of(&store.db, change)?)?;
            }
            close(store, req, change)
        }
        "enqueue" => {
            let change = a.need("change")?.to_string();
            let version = a.need("version")?.to_string();
            let message = a.text("message").unwrap_or("").to_string();
            let files = files(req)?;
            store.reconcile()?;
            Ok(PreparedWrite::Enqueue {
                change,
                version,
                message,
                files,
                request_id: a.text("request_id").map(str::to_string),
            })
        }
        // Main put back to a commit: one request for everything after it.
        "revert" if req.get("to").is_some_and(|to| !to.is_null()) => {
            let to = a
                .text("to")
                .ok_or_else(|| Error::new("usage", "字段 to 要写一个提交"))?;
            let upto = match req.get("upto") {
                None | Some(Value::Null) => None,
                Some(_) => Some(a.need("upto")?),
            };
            let ask = rollback::RollbackAsk {
                upto,
                message: a.text("message").unwrap_or(""),
                who: opt_who(req)?,
                request_id: a.text("request_id"),
            };
            Ok(PreparedWrite::Rollback(rollback::prepare_enqueue(
                store, to, ask,
            )?))
        }
        "revert" => {
            let who = opt_who(req)?;
            Ok(PreparedWrite::Revert(queue::prepare_revert(
                store,
                a.text("landing"),
                a.text("change"),
                a.text("message").unwrap_or(""),
                who,
                a.text("request_id"),
            )?))
        }
        "cancel" => {
            let id = a.entry()?;
            queue::ask_holders(store, &[id])?;
            Ok(PreparedWrite::Cancel { id })
        }
        "retry" => Ok(PreparedWrite::Retry { id: a.entry()? }),
        "advance" => {
            let who = opt_who(req)?;
            let ask = crate::advance::Ask {
                commit: a.need("commit")?,
                base: a.text("base"),
                merge: a.flag("merge"),
                landings: a.flag("landings"),
                message: a.text("message"),
                who,
            };
            Ok(PreparedWrite::Ready(crate::advance::advance(store, &ask)?))
        }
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
        Some(change) => merges::effective_base(store, change, None, base)?,
        None => store.git.tree_of(base)?,
    };
    let merged = store.merge3(&base_tree, tree, &main_tree)?;
    Ok(json!({
        "main": main, "main_tree": main_tree, "base_tree": base_tree,
        "tree": merged.tree, "conflicts": merged.conflicts,
    }))
}
