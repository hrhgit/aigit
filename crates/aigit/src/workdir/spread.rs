//! Spreading new `refs/aigit/main` into idle aigit work directories (`spread` and `catch_up`).
//! Kept separate from `mirror/align.rs` (branch alignment).
use super::done::end_if_done;
use super::state::{Following, LastLanded, STATE};
use super::{WorkDir, ask, strings, take_lock, text};
use crate::mirror::branch::{follows, worktrees};
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, test_pause, usable_dir};
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Main as it was when the work directories were last gone through.
pub(crate) const SPREAD_SEEN: &str = "spread_seen";
/// One program at a time goes through them.
const SPREAD_LOCK: &str = "spread.lock";
/// A command found running in a work directory is waited for this long,
/// once the other directories are done. Commands are short, and the one
/// likeliest to be found running is the `land` that has just been told
/// its landing is in.
const PATIENCE: Duration = Duration::from_secs(2);

/// Noted by a runner before it lands anything (or when `align` moves main),
/// using a monotonically increasing generation token (`OWED_GEN`, never reset)
/// copied to `OWED`, and cleared only once `spread` has succeeded for the
/// latest main without a newer `owe_spread` arriving in between. Still noted
/// while no runner lives (`workdir::runner_alive`): the one that was to take
/// main there died first, and a command that ends starts another
/// (`workdir::kick_runner`).
const OWED: &str = "spread_owed";
const OWED_GEN: &str = "spread_gen";

pub fn owe_spread(store: &Store) -> Result<()> {
    store.bump_spread_owed(OWED_GEN, OWED)
}

pub fn spread_owed_token(store: &Store) -> Result<Option<String>> {
    Ok(store.meta(OWED)?.filter(|v| !v.is_empty()))
}

pub fn spread_owed(store: &Store) -> bool {
    spread_owed_token(store).ok().flatten().is_some()
}

/// Clear `spread_owed` only if no newer `owe_spread` occurred since `token`
/// was read before `spread()`, no queue work remains, and `spread_seen`
/// matches current `refs/aigit/main` (when `aigit.follow` is on).
pub fn spread_paid(store: &Store, token: Option<&str>) -> Result<()> {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    let follow = follows(store);
    let current_main = if follow {
        store.git.ref_commit(MAIN)?
    } else {
        None
    };
    test_pause("spread_before_paid");
    let seen_check = follow
        .then_some(current_main.as_deref())
        .flatten()
        .map(|main| (SPREAD_SEEN, main));
    store.clear_spread_owed(OWED, token, seen_check)
}

/// Bring main into one work directory whose `(root, gitdir)` were already
/// discovered. `None`: a command or concurrent git ref/index update is busy
/// there (`spread` retries within `PATIENCE`). Non-transient errors are
/// recorded in that directory's own `catch_up_error` state instead of leaking
/// onto the current command's stderr.
fn carry(store: &Store, root: &Path, gitdir: &Path) -> Option<bool> {
    let mut wd = match WorkDir::open_if_free_at(store, root.to_path_buf(), gitdir.to_path_buf()) {
        Ok(None) => return None,
        Ok(Some(wd)) => wd,
        Err(_) => return Some(false),
    };
    match catch_up(store, &mut wd) {
        Ok(brought) => Some(brought),
        Err(e) if e.code == "busy" => None,
        Err(e) => {
            wd.state.catch_up_error = Some(e.message);
            let _ = wd.save();
            Some(false)
        }
    }
}

/// Our side, the work directories: bring main into those nobody is at work
/// in (`catch_up`). Returns the directories it was brought into.
///
/// Done by the queue runner when it has worked the queue through and let go
/// of it: nobody who waits for a landing waits for this. Whoever comes finds
/// nothing to do if the directories have been gone through for this main.
/// One at a time, and whoever waited looks again: the last to come sees the
/// last main. A directory left out (a command was running in it for too
/// long, or a file changed there is in the way) follows the next time main
/// moves, or when `sync` is run in it.
pub fn spread(store: &Store) -> Result<Vec<String>> {
    let due = || -> Result<Option<String>> {
        let main = store.git.ref_commit(MAIN)?;
        let seen = store.meta(SPREAD_SEEN)?;
        Ok(main.filter(|main| seen.as_deref() != Some(main.as_str())))
    };
    if !follows(store) || due()?.is_none() {
        return Ok(vec![]);
    }
    let _lock = take_lock(&store.dir.join(SPREAD_LOCK))?;
    let Some(main) = due()? else {
        return Ok(vec![]);
    };
    test_pause("spread");
    let mut brought = vec![];
    // Resolve `(root, gitdir)` once per worktree instead of repeating `WorkDir::find`
    // on every retry tick inside the patience loop.
    let mut busy: Vec<(String, PathBuf, PathBuf)> = worktrees(store)?
        .into_iter()
        .filter_map(|(dir, _)| {
            let path = usable_dir(&dir).ok()?;
            let (root, gitdir) = WorkDir::find(store, &path).ok()?;
            gitdir.join(STATE).is_file().then_some((dir, root, gitdir))
        })
        .collect();
    // All of them once; then, for `PATIENCE`, those a command was running in.
    let mut until = None;
    while !busy.is_empty() && until.is_none_or(|until| Instant::now() < until) {
        if until.is_some() {
            std::thread::sleep(Duration::from_millis(20));
        }
        busy.retain(|(dir, root, gitdir)| {
            let carried = carry(store, root, gitdir);
            if carried == Some(true) {
                brought.push(dir.clone());
            }
            carried.is_none()
        });
        until.get_or_insert_with(|| Instant::now() + PATIENCE);
    }
    store.set_meta(SPREAD_SEEN, &main)?;
    Ok(brought)
}

/// Main has moved and no command is running here: bring it into the files,
/// as `sync` run here would, but only into files this directory has not
/// changed itself. If a file changed here would have to be written, or main
/// and this directory conflict, nothing here is changed at all: that is left
/// to whoever works here. Returns whether main was brought in.
///
/// No new version is recorded here. Once the files match main with nothing
/// queued and no newer version from elsewhere, the change is closed here as
/// well (`end_if_done`), and a landed closure is remembered for one `status`.
pub fn catch_up(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    catch_up_inner(store, wd, true)
}

/// Same as `catch_up`, called while `mirror::branch::branch_lock` is already
/// held by the caller (which records `branch_seen` / clears `branch_note` itself).
pub(crate) fn catch_up_in_branch_lock(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    catch_up_inner(store, wd, false)
}

/// Restore private-index trust when a read-only `snapshot()` in `catch_up`
/// did not apply anything and `tree`/`base` still match the last published version.
fn restore_trust(
    wd: &mut WorkDir,
    had_trust: bool,
    tree: &str,
    head: &str,
    base: &str,
) -> Result<()> {
    if had_trust
        && wd.state.last_tree.as_deref() == Some(tree)
        && wd.state.last_base.as_deref() == Some(base)
    {
        wd.remember_index_snapshot(tree, head, base)?;
    }
    Ok(())
}

fn catch_up_inner(store: &Store, wd: &mut WorkDir, note_main_branch: bool) -> Result<bool> {
    // A program asked to bring main in last time, by a command that did not
    // live to look whether it did.
    if wd.settle_follow(store, note_main_branch)? {
        return Ok(true);
    }
    // A previous merge already wrote main into the files and has no unresolved
    // conflict markers left (e.g. interrupted at `merge_index`/`merge_head` or
    // resolved by an older CLI): finish moving HEAD and git's index first.
    let mut finalized_merge = false;
    if wd.state.merging.is_some()
        && wd.state.unresolved.is_empty()
        && super::git_busy(&wd.gitdir).is_none()
    {
        let tree = wd.snapshot()?;
        wd.finalize_with(store, &tree, note_main_branch)?;
        finalized_merge = wd.state.merging.is_none();
    }
    // Half way through something: for a command run here to finish.
    if wd.midway().is_some() {
        return Ok(false);
    }
    // No telling what the files are based on (no commit yet, a history of
    // its own, HEAD on a ref of ours): nothing to bring main into.
    let Ok(base) = wd.base(store) else {
        return Ok(false);
    };
    let Some(main_now) = store.git.ref_commit(MAIN)? else {
        return Ok(false);
    };
    if main_now == base {
        if wd.state.catch_up_error.take().is_some() {
            wd.save()?;
        }
        close_at_main(store, wd, &main_now)?;
        return Ok(finalized_merge);
    }
    // Its landing is waiting in the queue. The command that asked for it
    // takes main in when that is done, or the next one run here does.
    if let Some(change) = &wd.state.change {
        let st = ask(store, json!({"op": "status", "change": change}))?;
        let waiting = ["queued", "asking", "landing"];
        if waiting.iter().any(|state| st["queue"]["state"] == *state) {
            return Ok(false);
        }
    }
    let had_trust = wd.state.index_tree.is_some();
    let head = wd.head()?;
    let tree = wd.snapshot()?;
    let m = ask(
        store,
        json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
    )?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if main == base || !strings(&m["conflicts"]).is_empty() {
        restore_trust(wd, had_trust, &tree, &head, &base)?;
        return Ok(false);
    }
    // The files that would be written, and the files changed here.
    let written = store.changed_paths(&tree, &merged)?;
    let own = store.changed_paths(&text(&m["base_tree"]), &tree)?;
    let own: HashSet<String> = own.into_iter().collect();
    if written.iter().any(|path| own.contains(path)) {
        restore_trust(wd, had_trust, &tree, &head, &base)?;
        return Ok(false);
    }
    // Written by a program from outside (`follow.rs`): the same decision,
    // another hand.
    if let Some(line) = wd.follow_command()? {
        let run = Following {
            main,
            base,
            head,
            from: tree,
            to: merged,
        };
        return wd.follow_by(store, &line, run, note_main_branch);
    }
    match wd.apply(&tree, &merged) {
        // A file was touched just now, or one git does not track is in the way.
        Err(e) if e.code == "changed" => return Ok(false),
        other => other?,
    }
    wd.merging_in(main.clone())?;
    wd.taken_in(store, &merged, &main, &base, note_main_branch)?;
    Ok(true)
}

/// Already at main (e.g. `mirror::follow` fast-forwarded a clean main
/// checkout ahead of `spread`): close an open change whose files already
/// match main and that is not actively queued (#30 / #10).
fn close_at_main(store: &Store, wd: &mut WorkDir, main_now: &str) -> Result<()> {
    let Some(change) = wd.state.change.clone() else {
        return Ok(());
    };
    let st = ask(store, json!({"op": "status", "change": change}))?;
    let waiting = ["queued", "asking", "landing"];
    if waiting.iter().any(|state| st["queue"]["state"] == *state) {
        return Ok(());
    }
    let had_trust = wd.state.index_tree.is_some();
    let head = wd.head()?;
    let tree = wd.snapshot()?;
    if let Some(ended) = end_if_done(store, wd, &tree, main_now, Some(&st))? {
        if ended.reason == "landed" {
            wd.state.last_landed = Some(LastLanded {
                change: ended.change,
                title: ended.title,
                main: ended.landed_main.unwrap_or_else(|| main_now.to_string()),
            });
            wd.save()?;
        }
    } else {
        restore_trust(wd, had_trust, &tree, &head, main_now)?;
    }
    Ok(())
}
