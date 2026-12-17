//! Operation argument parsing and dispatch for the 12 JSON kernel requests.
//!
//! Top-level parameter allowlists, nested object keys (`publish.dir`,
//! `changes.events`, `who`, `expect`), `with` values, and all JSON types are
//! already validated in `spec::check_req`; readers on `Args` are infallible.
//! Opening reconcile/pass, post-op pass, conflict catch-up, and durability are
//! orchestrated in `request/mod.rs`.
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
        let v = self.0.get(k)?;
        debug_assert!(
            v.is_null() || v.is_string(),
            "spec must validate {k} as string|null"
        );
        v.as_str()
    }
    fn need(&self, k: &str) -> Result<&'a str> {
        self.text(k).ok_or_else(|| Self::missing(k))
    }
    fn int(&self, k: &str) -> Option<i64> {
        let v = self.0.get(k)?;
        debug_assert!(
            v.is_null() || v.as_i64().is_some(),
            "spec must validate {k} as int|null"
        );
        v.as_i64()
    }
    fn flag(&self, k: &str) -> bool {
        let Some(v) = self.0.get(k) else {
            return false;
        };
        debug_assert!(
            v.is_null() || v.is_boolean(),
            "spec must validate {k} as bool|null"
        );
        v.as_bool().unwrap_or(false)
    }
    fn str_list(&self, k: &str) -> Vec<String> {
        let Some(v) = self.0.get(k) else {
            return Vec::new();
        };
        debug_assert!(
            v.is_null() || v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            "spec must validate {k} as string[]|null"
        );
        v.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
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
            let only = a.str_list("kinds");
            let skip = a.str_list("exclude");
            let only: Vec<&str> = only.iter().map(String::as_str).collect();
            let skip: Vec<&str> = skip.iter().map(String::as_str).collect();
            let scope = match change.as_deref() {
                Some(ch) => events::Scope::ChangeAndCenter(ch),
                None => events::Scope::All,
            };
            events::events(store, &events_ask(req, scope, &only, &skip))
        }
        "queue" => {
            let all = a.flag("all");
            let entry_id = a.int("entry");
            if all && entry_id.is_some() {
                return err("usage", "queue 请求里 all 和 entry 不能同时写");
            }
            if queue_empty && !all && entry_id.is_none() {
                return Ok((json!({"entries": []}), false));
            }
            Ok((queue::list(store, all, entry_id)?, false))
        }
        "merge" => Ok((dispatch_merge(store, &a, main)?, false)),
        "publish" => {
            let ask = publish::PublishAsk {
                change: a.need("change")?,
                commit: a.need("commit")?,
                expect_latest: Expect::of(req).opt_str("latest"),
                title: a.text("title"),
                dir: req.get("dir").filter(|v| v.is_object()),
                head: a.text("head"),
            };
            Ok((publish::publish(store, main, ask)?, false))
        }
        "connect" => Ok((dispatch_connect(store, &a)?, false)),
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
    prepared: Option<crate::advance::PreparedRange>,
) -> Result<LockedOutcome> {
    let a = Args(req);
    match op {
        "close" => {
            let exp = Expect::of(req);
            let expect_not_queued = match exp.opt_bool("queued") {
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
            let expect_version = Expect::of(req).opt_str("version");
            let id = a.int("entry").ok_or_else(|| Args::missing("entry"))?;
            queue::cancel(store, id, expect_version, cur_main)
        }
        "verdict" => dispatch_verdict(store, req, &a, cur_main),
        "advance" => {
            let ask = crate::advance::Ask {
                commit: a.need("commit")?,
                expect_main: Expect::of(req).str("main"),
                merge: a.flag("merge"),
                shared: a.flag("shared"),
                message: a.text("message"),
                who: opt_who(req)?,
            };
            crate::advance::advance(store, &ask, prepared, cur_main, main_moved)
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
    // A field the chosen kind does not use is refused, not dropped (M-24):
    // a landing is the version author's, and only a landing counts files.
    if has_land && present("who") {
        return err("usage", "落地请求不带 who：落地记的是这一版的作者");
    }
    if !has_land && present("files") {
        return err("usage", "撤回和退回请求不带 files");
    }
    let message = a.text("message").unwrap_or("");
    let expect = Expect::of(req);
    if has_to {
        expect.only(&["main"])?;
        let Some(exp_main) = expect.str("main") else {
            return err("usage", "退回请求必须带 expect.main");
        };
        let to = a.need("to")?;
        return queue::enqueue_rollback(store, to, exp_main, message, opt_who(req)?, cur_main);
    }
    if has_revert {
        expect.only(&[])?;
        let landing = a.need("revert")?;
        return queue::enqueue_revert(store, landing, message, opt_who(req)?, cur_main);
    }
    let change = a.need("change")?;
    let version = a.need("version")?;
    let files = match a.int("files") {
        None => 0,
        Some(n) if n >= 0 => n,
        Some(_) => return err("usage", "请求的 files 要是不小于 0 的整数"),
    };
    expect.only(&["queue"])?;
    let asked = queue::Asked {
        message,
        files,
        observed: expect.get("queue"),
    };
    queue::enqueue_land(store, change, version, asked, cur_main)
}

fn dispatch_verdict(
    store: &Store,
    req: &Value,
    a: &Args<'_>,
    cur_main: &str,
) -> Result<LockedOutcome> {
    let by = match a.text("by") {
        None => return Err(Args::missing("by")),
        Some(s) if !s.trim().is_empty() && !s.contains(['\n', '\r', '\0']) => s,
        Some(_) => return err("usage", "verdict 的 by 要是非空字符串且不能包含换行"),
    };
    let commit = match a.text("commit") {
        None => return Err(Args::missing("commit")),
        Some(s) if !s.is_empty() => s,
        Some(_) => return err("usage", "verdict 的 commit 要是非空字符串"),
    };
    let decision = match req.get("decision") {
        None => return Err(Args::missing("decision")),
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(Decision::parse(s)?),
        Some(_) => unreachable!("spec validated decision as string|null"),
    };
    let message = a.text("message").unwrap_or("");
    let paths = req
        .get("paths")
        .filter(|v| v.is_array())
        .map(|_| a.str_list("paths"));
    let auto = a.flag("auto");
    let infra = match req.get("infra") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::Bool(true)) => Some("infra"),
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => unreachable!("spec validated infra as string|bool|null"),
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

/// What `events` asks for, read from validated `req` (`since`, `limit`, `on_disk`).
pub(crate) fn events_ask<'a>(
    req: &Value,
    scope: events::Scope<'a>,
    only: &'a [&'a str],
    skip: &'a [&'a str],
) -> events::Ask<'a> {
    let a = Args(req);
    events::Ask {
        since: a.int("since").unwrap_or(0),
        scope,
        limit: a.int("limit").unwrap_or(1000),
        on_disk: a.flag("on_disk"),
        kinds: events::Kinds { only, skip },
    }
}

/// Validated string list under `key` (`kinds`, `exclude`, `heads`).
pub(crate) fn kinds(req: &Value, key: &str) -> Vec<String> {
    Args(req).str_list(key)
}

fn opt_who(req: &Value) -> Result<Option<Who>> {
    match req.get("who") {
        None => Ok(None),
        Some(v) => Who::from_request(v),
    }
}

fn opt_non_empty_str<'a>(a: &Args<'a>, key: &str) -> Result<Option<&'a str>> {
    match a.text(key) {
        None => Ok(None),
        Some(s) if !s.is_empty() => Ok(Some(s)),
        Some(_) => err("usage", format!("请求的 {key} 要是非空字符串")),
    }
}

fn dispatch_connect(store: &Store, a: &Args<'_>) -> Result<Value> {
    let dir = match a.text("dir") {
        None => return Err(Args::missing("dir")),
        Some(s) if !s.is_empty() => s,
        Some(_) => return err("usage", "请求的 dir 要是非空字符串"),
    };
    let dir_id = opt_non_empty_str(a, "dir_id")?;
    let branch = opt_non_empty_str(a, "branch")?;
    let seq = store.record_dir_connected(dir, dir_id, branch)?;
    Ok(json!({"seq": seq}))
}

/// Sequence number of `version` (a commit, short ids allowed) within `change`.
fn version_seq(store: &Store, change: &str, version: &str) -> Result<i64> {
    let sha = store
        .git
        .rev(version)?
        .unwrap_or_else(|| version.to_string());
    #[cfg(feature = "native-store")]
    let owner = crate::store::native::Version::get(&store.db, &sha)?.map(|v| (v.change, v.seq));
    #[cfg(not(feature = "native-store"))]
    let owner: Option<(String, i64)> = crate::store::row(
        &store.db,
        "SELECT change_id, seq FROM versions WHERE commit_sha=?1",
        [&sha],
    )?;
    match owner {
        Some((c, seq)) if c == change => Ok(seq),
        _ => err("not_found", "这个改动没有这个版本"),
    }
}

fn dispatch_merge(store: &Store, a: &Args<'_>, main: &str) -> Result<Value> {
    let change = a.text("change");
    let tree = a.need("tree")?;
    let base = a.need("base")?;
    let theirs = opt_non_empty_str(a, "theirs")?;
    let version = opt_non_empty_str(a, "version")?;
    let change = change.map(|c| publish::resolve(&store.db, c)).transpose()?;
    // `version`: `tree` holds this change only up to that version, so only
    // landings of it and earlier versions move the base.
    let max_seq = match (change.as_deref(), version) {
        (_, None) => None,
        (None, Some(_)) => return err("usage", "带 version 时也要带 change"),
        (Some(change), Some(version)) => Some(version_seq(store, change, version)?),
    };
    let main_tree = store.git.tree_of(main)?;
    let theirs_tree = match theirs {
        Some(t) => store.git.tree_of(t)?,
        None => main_tree.clone(),
    };
    let base_tree = match change.as_deref() {
        Some(change) => {
            // Landings are placed by commit ids: short ids and names are
            // resolved first; a tree `theirs` counts as "now".
            let Some(base) = store.git.rev(base)? else {
                return err("usage", "带 change 时 base 要是提交，不能是树");
            };
            let theirs = theirs.map(|t| store.git.rev(t)).transpose()?.flatten();
            merges::effective_base(store, change, max_seq, &base, theirs.as_deref())?
        }
        None => store.git.tree_of(base)?,
    };
    let tree = store.git.tree_of(tree)?;
    let merged = store.merge3(&base_tree, &tree, &theirs_tree)?;
    Ok(json!({
        "main": main,
        "main_tree": main_tree,
        "theirs_tree": theirs_tree,
        "base_tree": base_tree,
        "tree": merged.tree,
        "conflicts": merged.conflicts,
    }))
}
