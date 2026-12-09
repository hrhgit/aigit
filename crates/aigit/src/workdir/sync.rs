//! Work-directory commands: `sync`, `new`, `close`, and `abandon`.
use super::done::end_if_done;
use super::publish::Adopt;
use super::report::report_with;
use super::{Describe, Outcome, WorkDir, ask, clean, strings, text};
use aigit_core::error::{Result, err};
use aigit_core::store::{Store, now, test_pause};
use serde_json::{Value, json};

/// `aigit sync`: record the current version, bring main into the files,
/// report. With `markers`, conflicts are written into the files to be resolved
/// (`aigit merge`); without, a conflict changes nothing.
pub fn sync(store: &Store, wd: &mut WorkDir, markers: bool, describe: &Describe) -> Result<Value> {
    wd.check_idle()?;
    wd.settle_follow(store, None)?;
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
    let base = loop {
        round += 1;
        if round > 8 {
            return err("busy", "这个改动一直有别人在发新版本，稍后再试");
        }
        wd.finalize(store, &tree)?;
        let base = wd.base(store)?;
        match wd.adopt(store, &tree, &base, markers)? {
            Adopt::No => {}
            Adopt::Conflict(paths) => {
                out.pending = paths;
                break base;
            }
            Adopt::Done(taken) => {
                tree = taken;
                out.merged = true;
                if !wd.state.unresolved.is_empty() {
                    break base;
                }
                continue;
            }
        }
        // Files that equal their base say nothing new; the change ends below.
        if store.git.tree_of(&base)? != tree {
            match wd.publish(store, &tree, &base, describe, None) {
                Ok(Some(version)) => {
                    out.published = Some(version);
                    describe = &empty;
                }
                Ok(None) => {}
                Err(e) if e.code == "stale" || e.code == "closed" => continue,
                Err(e) => return Err(e),
            }
        }
        if base == main {
            break base;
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
            break base;
        }
        let conflicts = strings(&m["conflicts"]);
        if !conflicts.is_empty() && !markers {
            out.pending = conflicts;
            break base;
        }
        let merged = text(&m["tree"]);
        wd.apply(&tree, &merged)?;
        out.merged |= merged != tree;
        tree = merged;
        wd.merging_in(main.clone())?;
        wd.state.unresolved = conflicts;
        wd.save()?;
        if !wd.state.unresolved.is_empty() {
            break base;
        }
        // Next round: move HEAD, and publish the version on its new base.
    };
    // Everything this directory had is in main: the change is done.
    finish_sync_outcome(store, wd, &mut out, &tree, &base, &main)?;
    report_with(store, wd, out, true, false)
}

fn finish_sync_outcome(
    store: &Store,
    wd: &mut WorkDir,
    out: &mut Outcome,
    tree: &str,
    base: &str,
    main: &str,
) -> Result<()> {
    let settled = base == main
        && out.pending.is_empty()
        && wd.state.unresolved.is_empty()
        && wd.state.merging.is_none();
    if settled && let Some(ended) = end_if_done(store, wd, tree, main, None)? {
        out.closed = Some((ended.change, ended.reason));
    }
    Ok(())
}

/// Ask the center to close `change`, saying why.
fn close_change(store: &Store, change: &str, reason: &str) -> Result<Value> {
    ask(
        store,
        json!({"op": "close", "change": change, "reason": reason}),
    )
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
    wd.settle_follow(store, None)?;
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
    if !wd.move_head(store, branch.as_deref(), &main, &head, false)? {
        return err(
            "busy",
            "这个目录的 HEAD 在放弃期间被别的 git 操作改了，再试一次",
        );
    }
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
