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
            // The newest event: a reader starts counting from it (`events`
            // with `since`). On the disk before it is told (`handle`).
            let last_event = events::last_event(store)?;
            Ok(json!({
                "main": main,
                "ref": MAIN,
                "branch": store.main_branch,
                "machine": store.machine_id()?,
                "merge_rules": store.policy()?.fingerprint,
                "last_event": last_event,
                "lands": queue::lands_here(store)?,
            }))
        }
        "status" => {
            store.reconcile()?;
            let change = publish::resolve(&store.db, a.need("change")?)?;
            match req.get("events") {
                None | Some(Value::Null) => publish::status(store, &change),
                Some(ask) => status_with_events(store, &change, ask, a.flag("on_disk")),
            }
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
            let change = a
                .text("change")
                .map(|c| publish::resolve(&store.db, c))
                .transpose()?;
            let only = kinds(req, "kinds")?;
            let skip = kinds(req, "exclude")?;
            let only: Vec<&str> = only.iter().map(String::as_str).collect();
            let skip: Vec<&str> = skip.iter().map(String::as_str).collect();
            events::events(store, &events_ask(req, change.as_deref(), &only, &skip))
        }
        "queue" => {
            let prefix = match req.get("request_prefix") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                Some(_) => return err("usage", "请求的 request_prefix 要是字符串"),
            };
            match prefix {
                Some(prefix) => super::asked::list_by_prefix(&store.db, prefix, a.flag("all")),
                None => queue::list(store, a.flag("all")),
            }
        }
        // By its number, or by the number of a request that got it.
        "entry" => {
            let main = store.reconcile()?;
            let out = match (a.int("entry"), a.text("request_id")) {
                (None, Some(id)) => super::asked::entry_of(&store.db, id)?,
                _ => queue::entry(store, a.entry()?)?,
            };
            super::entry_answer(store, out, Some(&main))
        }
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
            publish_head(req)?,
        )?))),
        "close" => {
            store.reconcile_for_write()?;
            let change = publish::resolve(&store.db, a.need("change")?)?;
            // Its requests are canceled the one way requests are: the plugin
            // that holds one is asked first (`queue/cancel.rs`). One that
            // closes only when nothing is in line cancels nothing.
            if !a.flag("unless_queued") {
                queue::ask_cancel_holders(store, &queue::unstarted_of(&store.db, &change)?)?;
            }
            close(store, req, &change)
        }
        "enqueue" => {
            let version = a.need("version")?.to_string();
            let message = a.text("message").unwrap_or("").to_string();
            let files = files(req)?;
            store.reconcile_for_write()?;
            let change = publish::resolve(&store.db, a.need("change")?)?;
            if let Some(id) = queue::replace_target(&store.db, &change, &version)? {
                queue::ask_replace_holders(store, id)?;
            }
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
            let entry = match req.get("entry") {
                None | Some(Value::Null) => None,
                Some(v) => match v.as_i64() {
                    Some(id) => Some(id),
                    None => return err("usage", "请求的 entry 要是整数"),
                },
            };
            let if_request = match req.get("if_request") {
                None | Some(Value::Null) => None,
                Some(Value::String(r)) => Some(r.clone()),
                Some(_) => return err("usage", "请求的 if_request 要是字符串"),
            };
            if entry.is_none() && if_request.as_deref().is_none_or(str::is_empty) {
                return match if_request {
                    Some(_) => err("usage", "请求的 if_request 不能为空"),
                    None => Err(Args::missing("entry")),
                };
            }
            // Refused before the plugin holding it is asked (it may act on
            // a cancel), and checked again in the write. When another active
            // requester still wants a shared entry, only this request is
            // withdrawn and the entry stays in line, so holders are not asked.
            let target = match (entry, &if_request) {
                (Some(id), None) => Some(id),
                (Some(id), Some(request)) => {
                    let check = super::asked::check_cancel(&store.db, id, request)?;
                    (!check.withdrawn
                        && !check.has_others
                        && queue::UNSTARTED.contains(&check.state.as_str()))
                    .then_some(id)
                }
                (None, Some(request)) => match super::asked::entry_id_of(&store.db, request)? {
                    Some(id) => {
                        let check = super::asked::check_cancel(&store.db, id, request)?;
                        (!check.withdrawn
                            && !check.has_others
                            && queue::UNSTARTED.contains(&check.state.as_str()))
                        .then_some(id)
                    }
                    None => None,
                },
                (None, None) => unreachable!(),
            };
            if let Some(id) = target {
                queue::ask_cancel_holders(store, &[id])?;
            }
            Ok(PreparedWrite::Cancel {
                id: entry,
                if_request,
                asked_holders: target.is_some(),
            })
        }
        "retry" => Ok(PreparedWrite::Retry { id: a.entry()? }),
        "advance" => {
            let who = opt_who(req)?;
            let landings_from = match req.get("landings_from") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                Some(_) => return err("usage", "请求的 landings_from 要是字符串"),
            };
            let rewind = match req.get("rewind") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return err("usage", "请求的 rewind 要是布尔值"),
            };
            let why = match req.get("why") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                Some(_) => return err("usage", "请求的 why 要是字符串"),
            };
            let ask = crate::advance::Ask {
                commit: a.need("commit")?,
                base: a.text("base"),
                merge: a.flag("merge"),
                landings: a.flag("landings"),
                landings_from,
                rewind,
                message: a.text("message"),
                why,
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
        merge_rules: store.policy()?.fingerprint.clone(),
    })
}

/// What `events` asks for, read from `req` (`since`, `limit`, `on_disk`).
fn events_ask<'a>(
    req: &Value,
    change: Option<&'a str>,
    only: &'a [&'a str],
    skip: &'a [&'a str],
) -> events::Ask<'a> {
    let a = Args(req);
    events::Ask {
        since: a.int("since").unwrap_or(0),
        change,
        limit: a.int("limit").unwrap_or(1000),
        on_disk: a.flag("on_disk"),
        kinds: events::Kinds { only, skip },
    }
}

/// `status` with `events` (`{"since", "limit", "kinds", "exclude",
/// "on_disk"}`, as for `op:"events"` about this change): the change and the
/// events after `since` read in one snapshot, so the two never disagree. The
/// reader's place is its own: nothing is moved, nothing is written for it
/// (`next` is made durable before the answer leaves, `request::handle`).
fn status_with_events(
    store: &Store,
    change: &str,
    ask: &Value,
    top_on_disk: bool,
) -> Result<Value> {
    if !ask.is_object() {
        return err("usage", "请求的 events 要是一个 JSON 对象");
    }
    let only = kinds(ask, "kinds")?;
    let skip = kinds(ask, "exclude")?;
    let only: Vec<&str> = only.iter().map(String::as_str).collect();
    let skip: Vec<&str> = skip.iter().map(String::as_str).collect();
    let mut ask = events_ask(ask, Some(change), &only, &skip);
    ask.on_disk |= top_on_disk;
    let machine = store.machine_id()?;
    let rules = store.policy()?.fingerprint.clone();
    store.read_snapshot(|db| {
        let mut out = publish::status_in(db, change, &machine, &rules)?;
        let read = events::read_in(store, db, &ask)?;
        out["events"] = read["events"].clone();
        out["next"] = read["next"].clone();
        Ok(out)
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
/// written, or nothing. The fields the kernel reads itself (`machine`,
/// `path`, `git_dir`, `id`) are text when they are there: one of another
/// kind is refused here rather than taken for some other directory.
fn origin(req: &Value) -> Result<Option<&Value>> {
    match req.get("dir") {
        None | Some(Value::Null) => Ok(None),
        Some(dir) if dir.is_object() => {
            for key in ["machine", "path", "git_dir", "id"] {
                if dir.get(key).is_some_and(|v| !v.is_string() && !v.is_null()) {
                    return err("usage", format!("请求的 dir.{key} 要是字符串"));
                }
            }
            Ok(Some(dir))
        }
        Some(_) => err("usage", "请求的 dir 要是一个 JSON 对象"),
    }
}

/// Optional work-directory `HEAD` commit sent with `publish`: a string or null.
fn publish_head(req: &Value) -> Result<Option<&str>> {
    match req.get("head") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => err("usage", "请求的 head 要是字符串"),
    }
}

/// Merge a work directory's current tree with main, by the same rule the queue uses.
fn merge(store: &Store, change: Option<&str>, tree: &str, base: &str) -> Result<Value> {
    let main = store.reconcile()?;
    let change = change.map(|c| publish::resolve(&store.db, c)).transpose()?;
    let main_tree = store.git.tree_of(&main)?;
    let base_tree = match change.as_deref() {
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
