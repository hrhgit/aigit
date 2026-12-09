//! Work-directory commands: `sync`, `land`, `new`, `close`, and `abandon`.
use super::publish::Adopt;
use super::report::report_with;
use super::runner::spawn_runner;
use super::{Describe, Outcome, StatusSnap, WorkDir, ask, ask_status, clean, strings, text};
use aigit_core::error::{Error, Result, err};
use aigit_core::store::{Store, failpoint, now, test_pause};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// What `end_if_done` closed, for callers that report or remember it.
pub(super) struct ClosedChange {
    pub change: String,
    pub reason: String,
    pub title: String,
    pub landed_main: Option<String>,
    pub status: StatusSnap,
}

/// `aigit sync`: record the current version, bring main into the files,
/// report. With `markers`, conflicts are written into the files to be resolved
/// (`aigit merge`); without, a conflict changes nothing.
pub fn sync(store: &Store, wd: &mut WorkDir, markers: bool, describe: &Describe) -> Result<Value> {
    wd.check_idle()?;
    wd.settle_follow(store, true)?;
    wd.check_resolved()?;
    wd.enlist()?;
    let mut out = Outcome::default();
    let empty = Describe::default();
    let mut describe = describe;
    let mut main = store.reconcile()?;
    // The files are read once. After that, what they contain changes only
    // by what this command itself puts into them, and that it knows.
    let mut tree = wd.snapshot()?;
    let mut round = 0;
    let (base, round_status) = loop {
        round += 1;
        if round > 8 {
            return err("busy", "这个改动一直有别人在发新版本，稍后再试");
        }
        wd.finalize(store, &tree)?;
        let base = wd.base(store)?;
        let mut round_status = match wd.adopt(store, &tree, &base, markers)? {
            Adopt::No(st) => st,
            Adopt::Conflict(paths) => {
                out.pending = paths;
                break (base, None);
            }
            Adopt::Done(taken) => {
                tree = taken;
                out.merged = true;
                if !wd.state.unresolved.is_empty() {
                    break (base, None);
                }
                continue;
            }
        };
        // Files that equal their base say nothing new; the change ends below.
        if store.git.tree_of(&base)? != tree {
            match wd.publish(store, &tree, &base, describe, None, round_status.take()) {
                Ok(published) => {
                    if let Some(version) = published.version {
                        out.published = Some(version);
                        describe = &empty;
                    }
                    round_status = published.status;
                }
                Err(e) if e.code == "stale" || e.code == "closed" => continue,
                Err(e) => return Err(e),
            }
        }
        if base == main {
            break (base, round_status);
        }
        test_pause("merge");
        let m = ask(
            store,
            json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
        )?;
        // Main may have moved since we looked. The main this merge was made
        // with is the one we take in, and there we stop: a main that keeps
        // moving could be chased for ever, and the queue forms its candidate
        // on the newest main whatever this directory is based on.
        main = text(&m["main"]);
        if base == main {
            break (base, None);
        }
        let conflicts = strings(&m["conflicts"]);
        if !conflicts.is_empty() && !markers {
            out.pending = conflicts;
            break (base, None);
        }
        let merged = text(&m["tree"]);
        wd.apply(&tree, &merged)?;
        out.merged |= merged != tree;
        tree = merged;
        wd.merging_in(main.clone())?;
        wd.state.unresolved = conflicts;
        wd.save()?;
        if !wd.state.unresolved.is_empty() {
            break (base, None);
        }
        // Next round: move HEAD, and publish the version on its new base.
    };
    // Everything this directory had is in main: the change is done.
    finish_sync_outcome(store, wd, &mut out, &tree, &base, &main, round_status)?;
    Ok(report_with(store, wd, out, true, false)?.0)
}

fn finish_sync_outcome(
    store: &Store,
    wd: &mut WorkDir,
    out: &mut Outcome,
    tree: &str,
    base: &str,
    main: &str,
    round_status: Option<StatusSnap>,
) -> Result<()> {
    let settled = base == main
        && out.pending.is_empty()
        && wd.state.unresolved.is_empty()
        && wd.state.merging.is_none();
    if settled
        && let Some(ended) = end_if_done(
            store,
            wd,
            tree,
            main,
            round_status.as_ref().map(|s| &s.value),
        )?
    {
        out.closed = Some((ended.change, ended.reason));
        out.status = Some(ended.status);
    } else {
        out.status = round_status;
    }
    Ok(())
}

/// Whether `st` records a reverted landing whose revert commit is not yet an
/// ancestor of the change's latest version base. In that case, local files
/// matching `main` reflect absorbing the revert (e.g. a crash between
/// `op:"close"` and saving `aigit-work.json` before `revert`), not the author
/// undoing a new post-revert version.
fn reverted_without_followup(store: &Store, st: &Value) -> Result<bool> {
    let Some(landings) = st["landed"].as_array() else {
        return Ok(false);
    };
    let latest_base = st["version"]["base"].as_str();
    for landing in landings {
        let Some(rev_main) = landing["reverted"].as_str() else {
            continue;
        };
        let after_revert = match latest_base {
            Some(base) => store.git.is_ancestor(rev_main, base)?,
            None => false,
        };
        if !after_revert {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The files hold exactly what main holds, and the directory is at main
/// with nothing half done: everything its change had is in main, or was
/// taken back out of the files. The change ends, as landed if a landing of
/// it is in effect, else as empty. The caller has checked that the
/// directory is at `main` and settled. Always passes `unless_queued: true`
/// so an in-flight landing request decides the outcome.
pub(super) fn end_if_done(
    store: &Store,
    wd: &mut WorkDir,
    tree: &str,
    main: &str,
    known_status: Option<&Value>,
) -> Result<Option<ClosedChange>> {
    let Some(change) = wd.state.change.clone() else {
        return Ok(None);
    };
    if tree != store.git.tree_of(main)? {
        return Ok(None);
    }
    let fetched;
    let st = match known_status {
        Some(st) if st["change"]["id"].as_str() == Some(change.as_str()) => st,
        _ => {
            fetched = ask(store, json!({"op": "status", "change": change}))?;
            &fetched
        }
    };
    if st["change"]["state"] != "open" {
        wd.forget();
        wd.save()?;
        return Ok(None);
    }
    // Someone else has published a newer one (`adopt` takes it in): what
    // it has is not in the files yet.
    let newest = st["version"]["commit"].as_str();
    if newest.is_some() && newest != wd.state.last_version.as_deref() {
        return Ok(None);
    }
    let landed_main = st["landed"]
        .as_array()
        .and_then(|a| a.iter().rfind(|l| l["reverted"].is_null()))
        .and_then(|l| l["main"].as_str())
        .map(str::to_string);
    if landed_main.is_none() && reverted_without_followup(store, st)? {
        wd.forget();
        wd.save()?;
        return Ok(None);
    }
    let reason = if landed_main.is_some() {
        "landed"
    } else {
        "empty"
    };
    let req = json!({"op": "close", "change": change, "reason": reason, "unless_queued": true});
    let closed = ask_status(store, req)?;
    if closed.value["change"]["state"] == "open" {
        return Ok(None);
    }
    failpoint("close_forget");
    let title = text(&st["change"]["title"]);
    wd.forget();
    wd.save()?;
    Ok(Some(ClosedChange {
        change,
        reason: reason.to_string(),
        title,
        landed_main,
        status: closed,
    }))
}

/// Ask the center to close `change`, saying why.
fn close_change(store: &Store, change: &str, reason: &str) -> Result<Value> {
    ask(
        store,
        json!({"op": "close", "change": change, "reason": reason}),
    )
}

pub fn wait_for(store: &Store, id: i64) -> Result<Value> {
    let start = Instant::now();
    let mut kicked = Instant::now();
    loop {
        let entry = ask(store, json!({"op": "entry", "entry": id}))?;
        if !matches!(
            entry["state"].as_str(),
            Some("queued" | "asking" | "landing")
        ) {
            return Ok(entry);
        }
        if kicked.elapsed() > Duration::from_secs(2) {
            spawn_runner(&store.git.common, &store.dir);
            kicked = Instant::now();
        }
        let pause = if start.elapsed() < Duration::from_secs(2) {
            10
        } else {
            100
        };
        std::thread::sleep(Duration::from_millis(pause));
    }
}

pub fn rejection(entry: &Value) -> String {
    let detail = &entry["detail"];
    let is_undo = matches!(entry["kind"].as_str(), Some("revert" | "rollback"))
        || entry["to"].is_string()
        || entry["reverts"].is_string()
        || detail["to"].is_string();
    let what = if is_undo {
        "撤回请求"
    } else {
        "落地请求"
    };
    match entry["reason"].as_str().unwrap_or("") {
        "conflict" if is_undo => {
            "撤回请求被退回：后来的落地改过同一处，反过来并不上。主干没动".to_string()
        }
        "conflict" => "落地请求被退回：和主干冲突。运行 aigit merge 解决后再落地".to_string(),
        "missing" => format!("{what}被退回：主干上已经没有它说的那个提交了"),
        "hook" => format!("{what}被退回：hook 不放行。{}", text(&detail["message"])),
        "main_moved" => format!("{what}被退回：主干一直在变，试了多次都没赶上"),
        "error" => format!(
            "{what}被退回：处理时出错（{}）。可以再试一次",
            text(&detail["message"])
        ),
        other => format!("{what}被退回：{other}"),
    }
}

/// `aigit land`: sync, then ask for the current version to be landed.
/// Returns the report and the exit code (2: the hook said to wait).
pub fn land(
    store: &Store,
    wd: &mut WorkDir,
    message: &str,
    wait: bool,
    describe: &Describe,
) -> Result<(Value, i32)> {
    let before = sync(store, wd, false, describe)?;
    let pending = strings(&before["pending"]);
    if !pending.is_empty() {
        let e = Error::new(
            "conflict",
            "和主干有冲突，没法落地。运行 aigit merge 把冲突写进文件，解完再落地",
        );
        return Err(e.with(json!({"paths": pending})));
    }
    let (Some(change), Some(version)) = (wd.state.change.clone(), wd.state.last_version.clone())
    else {
        return err("nothing", "没有要落地的内容：这个目录和主干一样");
    };
    let entry = ask(
        store,
        json!({"op": "enqueue", "change": change, "version": version, "message": message}),
    )?;
    if !wait {
        return Ok((json!({"entry": entry}), 0));
    }
    spawn_runner(&store.git.common, &store.dir);
    wd.pause()?;
    store.git.rest(); // the wait may be long, and asks git nothing
    let waited = wait_for(store, entry["entry"].as_i64().unwrap_or(0));
    test_pause("landed");
    wd.resume(store)?;
    let entry = waited?;
    match entry["state"].as_str().unwrap_or("") {
        "landed" | "noop" => match sync(store, wd, false, &Describe::default()) {
            Ok(work) => Ok((json!({"entry": entry, "work": work}), 0)),
            // It did land. Only this directory could not catch up: say both.
            Err(e) => {
                let report =
                    json!({"entry": entry, "work": Value::Null, "work_error": e.to_json()});
                Ok((report, 0))
            }
        },
        _ => {
            let why = rejection(&entry);
            not_landed(entry, "落地请求", why)
        }
    }
}

/// A request waited for that has not landed (`what` it was): the hook said
/// to wait (exit code 2), it was canceled, or it was turned down (`why`).
pub fn not_landed(entry: Value, what: &str, why: String) -> Result<(Value, i32)> {
    match entry["state"].as_str().unwrap_or("") {
        "waiting" => Ok((json!({"entry": entry}), 2)),
        "canceled" => {
            let text = match entry["reason"] == "replaced" {
                true => format!("这次{what}被同一个改动更新的一版顶替了，落的是新的那一版"),
                false => format!("这次{what}被取消了"),
            };
            let e = Error::new("canceled", text);
            Err(e.with(json!({"entry": entry})))
        }
        _ => {
            let paths = entry["detail"]["paths"].clone();
            Err(Error::new("rejected", why).with(json!({"entry": entry, "paths": paths})))
        }
    }
}

/// `aigit new`: what is done here from now on is another change.
pub fn new_change(store: &Store, wd: &mut WorkDir, title: Option<&str>) -> Result<Value> {
    let old = wd.state.change.clone();
    if let Some(change) = &old {
        close_change(store, change, "replaced")?;
    }
    wd.forget();
    wd.state.last_landed = None;
    wd.state.title = title.map(clean).filter(|t| !t.is_empty());
    wd.save()?;
    Ok(json!({"closed": old, "title": wd.state.title}))
}

/// `aigit close`: close this directory's change, or any change by id. Files stay as they are.
pub fn close(store: &Store, wd: Option<&mut WorkDir>, id: Option<&str>) -> Result<Value> {
    let change = match id {
        Some(id) => text(&ask(store, json!({"op": "show", "id": id}))?["change"]["id"]),
        None => match wd.as_ref().and_then(|w| w.state.change.clone()) {
            Some(change) => change,
            None => {
                let text = "这个目录没有进行中的改动；要关别的改动请给出改动号";
                return err("nothing", text);
            }
        },
    };
    let status = close_change(store, &change, "closed")?;
    if let Some(wd) = wd
        && wd.state.change.as_deref() == Some(change.as_str())
    {
        wd.forget();
        wd.save()?;
    }
    Ok(status)
}

/// `aigit abandon`: drop what this directory has that main does not, and be
/// at main as it is now. The content is kept under a ref first, so it can be
/// taken back.
pub fn abandon(store: &Store, wd: &mut WorkDir) -> Result<Value> {
    wd.check_idle()?;
    wd.settle_follow(store, true)?;
    let main = store.reconcile()?;
    let tree = wd.snapshot()?;
    let main_tree = store.git.tree_of(&main)?;
    let head = wd.head()?;
    let branch = wd.branch()?;
    let note = "aigit: 放弃前的备份\n";
    let backup = store
        .git
        .commit_tree(&tree, &[&head], note, &wd.ident(), now())?;
    let kept = format!("refs/aigit/abandoned/{backup}");
    store.git.update_ref(&kept, &backup, None)?;
    wd.apply(&tree, &main_tree)?;
    // git's index first, HEAD second, as when main is merged in: stopped in
    // between, running this again finishes it.
    wd.git.run(&["read-tree", "--reset", &main_tree])?;
    if !wd.move_head(branch.as_deref(), &main, &head)? {
        return err(
            "busy",
            "这个目录的 HEAD 在放弃期间被别的 git 操作改了，再试一次",
        );
    }
    crate::mirror::note_branch_moved(store, branch.as_deref(), &main)?;
    let change = wd.state.change.clone();
    if let Some(change) = &change {
        close_change(store, change, "abandoned")?;
    }
    wd.forget();
    wd.state.last_landed = None;
    wd.state.catch_up_error = None;
    wd.state.merging = None;
    wd.state.unresolved.clear();
    wd.save()?;
    Ok(json!({"abandoned": change, "backup": backup, "main": main}))
}
