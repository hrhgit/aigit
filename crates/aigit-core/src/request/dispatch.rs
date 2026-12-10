//! Operation argument parsing and dispatch for the 12 JSON kernel requests.
//!
//! Top-level parameter allowlists, `expect` keys, and `with` keys are already
//! validated in `spec::check_req`; opening reconcile/pass, post-op pass,
//! conflict catch-up, and durability are orchestrated in `request/mod.rs`.
use super::LockedOutcome;
use super::expect::Expect;
use crate::error::{Error, Result, err};
use crate::names::Who;
use crate::queue::verdicts::{Decision, VerdictWrite};
use crate::store::{MAIN, Store};
use crate::{events, merges, publish, queue};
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
    fn flag(&self, k: &str) -> bool {
        self.0.get(k).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// Dispatch the 7 operations that run without holding `queue.lock` across their body.
/// Returns `(answer, already_durable)` where `already_durable` is true when the
/// op already verified `MAX(events.seq) <= events_durable` (or `on_disk: true`)
/// inside its snapshot.
pub(super) fn execute_unlocked(
    store: &Store,
    op: &str,
    req: &Value,
    main: &str,
    queue_empty: bool,
    on_disk: bool,
) -> Result<(Value, bool)> {
    let a = Args(req);
    match op {
        "main" => {
            let (raw_last, wanted, durable, machine) = store.main_summary()?;
            let last_event = if on_disk {
                raw_last.min(durable)
            } else {
                raw_last
            };
            let out = json!({
                "main": main,
                "ref": MAIN,
                "branch": store.main_branch,
                "machine": machine,
                "merge_rules": store.policy()?.fingerprint,
                "last_event": last_event,
                "wanted": wanted,
            });
            Ok((out, on_disk || raw_last <= durable))
        }
        "changes" => {
            let ask = publish::ChangesAsk::of(req)?;
            publish::changes(store, &ask, on_disk)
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
            let all = match req.get("all") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return err("usage", "请求的 all 要是布尔值"),
            };
            let entry_id = match req.get("entry") {
                None | Some(Value::Null) => None,
                Some(v) => Some(
                    v.as_i64()
                        .ok_or_else(|| Error::new("usage", "请求的 entry 要是整数"))?,
                ),
            };
            if all && entry_id.is_some() {
                return err("usage", "queue 请求里 all 和 entry 不能同时写");
            }
            if queue_empty && !all && entry_id.is_none() {
                return Ok((json!({"entries": []}), false));
            }
            Ok((queue::list(store, all, entry_id)?, false))
        }
        "merge" => Ok((dispatch_merge(store, req, &a, main)?, false)),
        "publish" => {
            let expect = Expect::from_request(req, &["latest"])?;
            let ask = publish::PublishAsk {
                change: a.need("change")?,
                commit: a.need("commit")?,
                expect_latest: expect.opt_str("latest")?,
                title: a.text("title"),
                dir: origin(req)?,
                head: publish_head(req)?,
            };
            Ok((publish::publish(store, main, ask)?, false))
        }
        "connect" => Ok((dispatch_connect(store, req)?, false)),
        other => err("usage", format!("不认识的请求：{other}")),
    }
}

/// Dispatch the 5 write operations that execute under `queue.lock`.
pub(super) fn execute_locked(
    store: &Store,
    op: &str,
    req: &Value,
    cur_main: &mut String,
    main_moved: &mut bool,
) -> Result<LockedOutcome> {
    let a = Args(req);
    match op {
        "close" => {
            let expect = Expect::from_request(req, &["queued"])?;
            let expect_not_queued = match expect.opt_bool("queued")? {
                None => false,
                Some(false) => true,
                Some(true) => return err("usage", "close 的 expect.queued 只认 false"),
            };
            publish::close_change(
                store,
                a.need("change")?,
                a.text("reason").unwrap_or("closed"),
                expect_not_queued,
                cur_main,
            )
        }
        "enqueue" => dispatch_enqueue(store, req, &a, cur_main),
        "cancel" => {
            let expect = Expect::from_request(req, &["version"])?;
            let expect_version = expect.opt_str("version")?;
            let id = match req.get("entry") {
                None | Some(Value::Null) => return Err(Args::missing("entry")),
                Some(v) => v
                    .as_i64()
                    .ok_or_else(|| Error::new("usage", "请求的 entry 要是整数"))?,
            };
            queue::cancel(store, id, expect_version, cur_main)
        }
        "verdict" => dispatch_verdict(store, req, cur_main),
        "advance" => {
            let expect = Expect::from_request(req, &["main"])?;
            let expect_main = match expect.opt_str("main")? {
                None => None,
                Some(Some(s)) => Some(s),
                Some(None) => return err("usage", "advance 的 expect.main 要是字符串"),
            };
            let ask = crate::advance::Ask {
                commit: a.need("commit")?,
                expect_main,
                merge: a.flag("merge"),
                message: a.text("message"),
                who: opt_who(req)?,
            };
            crate::advance::advance(store, &ask, cur_main, main_moved)
        }
        other => err("usage", format!("不认识的请求：{other}")),
    }
}

fn dispatch_enqueue(
    store: &Store,
    req: &Value,
    a: &Args<'_>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let present = |k: &str| req.get(k).is_some_and(|v| !v.is_null());
    let has_land = present("change") || present("version");
    let has_revert = present("revert");
    let has_to = present("to");
    let count = usize::from(has_land) + usize::from(has_revert) + usize::from(has_to);
    if count == 0 {
        return err(
            "usage",
            "enqueue 请求要写 change 和 version、revert 或 to 中的一种",
        );
    }
    if count > 1 {
        return err(
            "usage",
            "enqueue 请求里 change/version、revert、to 只能写一种",
        );
    }
    let message = a.text("message").unwrap_or("");
    if has_to {
        let expect = Expect::from_request(req, &["main"])?;
        let Some(Some(exp_main)) = expect.opt_str("main")? else {
            return err("usage", "退回请求必须带 expect.main");
        };
        let to = a
            .text("to")
            .ok_or_else(|| Error::new("usage", "字段 to 要写一个提交"))?;
        return queue::enqueue_rollback(store, to, exp_main, message, opt_who(req)?, cur_main);
    }
    Expect::from_request(req, &[])?;
    if has_revert {
        let landing = a
            .text("revert")
            .ok_or_else(|| Error::new("usage", "字段 revert 要写一次落地的提交"))?;
        return queue::enqueue_revert(store, landing, message, opt_who(req)?, cur_main);
    }
    let change = a.need("change")?;
    let version = a.need("version")?;
    let asked = queue::Asked {
        message,
        files: files(req)?,
    };
    queue::enqueue_land(store, change, version, asked, cur_main)
}

fn dispatch_verdict(store: &Store, req: &Value, cur_main: &str) -> Result<LockedOutcome> {
    let by = match req.get("by") {
        None | Some(Value::Null) => return Err(Args::missing("by")),
        Some(Value::String(s)) if !s.trim().is_empty() && !s.contains(['\n', '\r', '\0']) => {
            s.as_str()
        }
        Some(_) => return err("usage", "verdict 的 by 要是非空字符串且不能包含换行"),
    };
    let commit = match req.get("commit") {
        None | Some(Value::Null) => return Err(Args::missing("commit")),
        Some(Value::String(s)) if !s.is_empty() => s.as_str(),
        Some(_) => return err("usage", "verdict 的 commit 要是非空字符串"),
    };
    let decision = match req.get("decision") {
        None => return Err(Args::missing("decision")),
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(Decision::parse(s)?),
        Some(_) => {
            return err(
                "usage",
                "verdict 的 decision 只认 pass、fail、pending 或 null",
            );
        }
    };
    let message = match req.get("message") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return err("usage", "verdict 的 message 要是字符串"),
    };
    let paths = match req.get("paths") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) if arr.iter().all(Value::is_string) => Some(
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        ),
        Some(_) => return err("usage", "verdict 的 paths 要是字符串列表"),
    };
    let auto = match req.get("auto") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return err("usage", "verdict 的 auto 要是布尔值"),
    };
    let infra = match req.get("infra") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::Bool(true)) => Some("infra"),
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return err("usage", "verdict 的 infra 要是字符串、布尔值或 null"),
    };
    queue::verdict(
        store,
        &VerdictWrite {
            by,
            commit,
            decision,
            message,
            paths,
            auto,
            infra,
        },
        cur_main,
    )
}

/// What `events` asks for, read from `req` (`since`, `limit`, `on_disk`).
pub(crate) fn events_ask<'a>(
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

fn opt_who(req: &Value) -> Result<Option<Who>> {
    match req.get("who") {
        None => Ok(None),
        Some(v) => Who::from_request(v),
    }
}

/// A list of event kinds under `key` (`kinds`, `exclude`): strings, or nothing.
pub(crate) fn kinds(req: &Value, key: &str) -> Result<Vec<String>> {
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

/// How many of the files a landing changes its first line names (`enqueue`'s `files`).
fn files(req: &Value) -> Result<i64> {
    match req.get("files") {
        None | Some(Value::Null) => Ok(0),
        Some(n) => match n.as_i64() {
            Some(n) if n >= 0 => Ok(n),
            _ => err("usage", "请求的 files 要是不小于 0 的整数"),
        },
    }
}

/// Where a version is sent from (`publish`'s `dir`).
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

fn opt_non_empty_str<'a>(req: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(s.as_str())),
        Some(_) => err("usage", format!("请求的 {key} 要是非空字符串")),
    }
}

fn dispatch_connect(store: &Store, req: &Value) -> Result<Value> {
    let dir = match req.get("dir") {
        None | Some(Value::Null) => return Err(Args::missing("dir")),
        Some(Value::String(s)) if !s.is_empty() => s.as_str(),
        Some(_) => return err("usage", "请求的 dir 要是非空字符串"),
    };
    let dir_id = opt_non_empty_str(req, "dir_id")?;
    let branch = opt_non_empty_str(req, "branch")?;
    let seq = store.record_dir_connected(dir, dir_id, branch)?;
    Ok(json!({"seq": seq}))
}

fn dispatch_merge(store: &Store, req: &Value, a: &Args<'_>, main: &str) -> Result<Value> {
    let change = match req.get("change") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return err("usage", "请求的 change 要是字符串"),
    };
    let tree = a.need("tree")?;
    let base = a.need("base")?;
    let theirs = opt_non_empty_str(req, "theirs")?;
    let change = change.map(|c| publish::resolve(&store.db, c)).transpose()?;
    let main_tree = store.git.tree_of(main)?;
    let theirs_tree = match theirs {
        Some(t) => store.git.tree_of(t)?,
        None => main_tree.clone(),
    };
    let base_tree = match change.as_deref() {
        Some(change) => merges::effective_base(store, change, None, base)?,
        None => store.git.tree_of(base)?,
    };
    let merged = store.merge3(&base_tree, tree, &theirs_tree)?;
    Ok(json!({
        "main": main,
        "main_tree": main_tree,
        "theirs_tree": theirs_tree,
        "base_tree": base_tree,
        "tree": merged.tree,
        "conflicts": merged.conflicts,
    }))
}
