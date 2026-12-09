//! Spreading new `refs/aigit/main` into idle aigit work directories (`spread` and `catch_up`).
//! Kept separate from `mirror/align.rs` (branch alignment).
use super::state::{Following, STATE};
use super::{TryOpen, WorkDir, ask, strings, take_lock, text};
use crate::mirror::branch::{branch_ref, follows, seen_key, worktrees};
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

enum Carry {
    Brought,
    Skipped,
    Retry,
}

/// Bring main into one work directory whose `(root, gitdir)` were already
/// discovered. `Retry`: a short-lived command or concurrent git ref/index lock
/// is busy there (`spread` retries within `PATIENCE`). Long-lived holds and
/// waiting `land` commands skip immediately without spinning `spread.lock` (M19).
/// Non-transient errors are recorded in that directory's own `catch_up_error`
/// state instead of leaking onto the current command's stderr.
fn carry(store: &Store, root: &Path, gitdir: &Path) -> Carry {
    let mut wd = match WorkDir::open_if_free_at(store, root.to_path_buf(), gitdir.to_path_buf()) {
        Ok(TryOpen::Free(wd)) => wd,
        Ok(TryOpen::CommandBusy) => return Carry::Retry,
        Ok(TryOpen::Occupied) | Err(_) => return Carry::Skipped,
    };
    match catch_up(store, &mut wd) {
        Ok(true) => Carry::Brought,
        Ok(false) => Carry::Skipped,
        Err(e) if e.code == "busy" => Carry::Retry,
        Err(e) => {
            wd.state.catch_up_error = Some(e.message);
            let _ = wd.save();
            Carry::Skipped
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
    // Resolve `(root, gitdir)` once per live worktree instead of repeating `WorkDir::find`
    // on every retry tick inside the patience loop. Skip unmounted or vanished worktrees
    // before `WorkDir::find` so a nested path never resolves to a parent repository.
    let mut busy: Vec<(String, PathBuf, PathBuf)> = worktrees(store)?
        .into_iter()
        .filter_map(|(dir, _)| {
            let path = usable_dir(&dir).ok()?;
            if std::fs::metadata(path.join(".git")).is_err() {
                return None;
            }
            let (root, gitdir) = WorkDir::find(store, &path).ok()?;
            gitdir.join(STATE).is_file().then_some((dir, root, gitdir))
        })
        .collect();
    // All of them once; then, for `PATIENCE`, only those a short-lived command was running in.
    let mut until = None;
    while !busy.is_empty() && until.is_none_or(|until| Instant::now() < until) {
        if until.is_some() {
            std::thread::sleep(Duration::from_millis(20));
        }
        busy.retain(|(dir, root, gitdir)| match carry(store, root, gitdir) {
            Carry::Brought => {
                brought.push(dir.clone());
                false
            }
            Carry::Skipped => false,
            Carry::Retry => true,
        });
        until.get_or_insert_with(|| Instant::now() + PATIENCE);
    }
    store.set_meta(SPREAD_SEEN, &main)?;
    Ok(brought)
}

/// Detailed result of `catch_up_outcome` so `mirror::follow` can tell transient
/// deferral (in-flight queue entry, concurrent git op) apart from a genuine block.
pub(crate) enum CatchUpOutcome {
    /// Main was brought in and HEAD advanced.
    Brought,
    /// Nothing to do right now, or deferred (queued landing, concurrent git edit/branch move).
    Deferred,
    /// Blocked by local edits on changed files, conflict, ignored file, or failed followCommand.
    Blocked(Option<String>),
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
    Ok(matches!(
        catch_up_outcome(store, wd, None)?,
        CatchUpOutcome::Brought
    ))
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

/// Check that the mirrored `aigit.main` branch is still checked out at `head`,
/// matches `branch_seen:<main>`, and can strictly fast-forward to `target`.
fn main_branch_ready(
    store: &Store,
    wd: &WorkDir,
    main_ref: &str,
    head: &str,
    target: &str,
) -> Result<bool> {
    wd.refresh_position();
    if wd.branch().ok().flatten().as_deref() != Some(main_ref)
        || wd.head().ok().as_deref() != Some(head)
    {
        return Ok(false);
    }
    if store.meta(&seen_key(store))?.as_deref() != Some(head) {
        return Ok(false);
    }
    store.git.is_ancestor(head, target)
}

/// Finish any pending `following` (from a killed `followCommand`) or resolved
/// `merging` record before evaluating a new catch-up step.
fn settle_pending(store: &Store, wd: &mut WorkDir, expected: Option<&str>) -> Result<bool> {
    let mut progressed = wd.settle_follow(store, expected)?;
    if wd.state.merging.is_some()
        && wd.state.unresolved.is_empty()
        && super::git_busy(&wd.gitdir).is_none()
    {
        let tree = wd.snapshot()?;
        if wd.finalize_auto(store, &tree, expected)? {
            progressed = true;
        }
    }
    Ok(progressed)
}

/// Unified catch-up used by both `spread` and `mirror::follow` (always runs
/// outside `branch.lock`; moving `refs/heads/<main>` goes through `move_branch_ref`).
pub(crate) fn catch_up_outcome(
    store: &Store,
    wd: &mut WorkDir,
    expected_main_branch: Option<&str>,
) -> Result<CatchUpOutcome> {
    wd.refresh_position();
    let main_ref = branch_ref(store);
    let cur_branch = wd.branch()?;
    if let Some(want) = expected_main_branch
        && cur_branch.as_deref() != Some(want)
    {
        return Ok(CatchUpOutcome::Deferred);
    }
    let on_main = cur_branch.as_deref() == Some(main_ref.as_str());
    let head = wd.head()?;
    if on_main && store.meta(&seen_key(store))?.as_deref() != Some(head.as_str()) {
        // User moved `refs/heads/<main>` with git (e.g. `git reset --hard` or `git commit`):
        // never touch files or HEAD here (S4 / S1); leave for next `take_in`.
        return Ok(CatchUpOutcome::Deferred);
    }
    let expected = on_main.then_some(main_ref.as_str());
    let progressed = settle_pending(store, wd, expected)?;
    let or_brought = |other: CatchUpOutcome| {
        if progressed {
            CatchUpOutcome::Brought
        } else {
            other
        }
    };
    if wd.midway().is_some() {
        return Ok(or_brought(CatchUpOutcome::Blocked(None)));
    }
    let Ok(base) = wd.base(store) else {
        return Ok(or_brought(CatchUpOutcome::Deferred));
    };
    let Some(main_now) = store.git.ref_commit(MAIN)? else {
        return Ok(or_brought(CatchUpOutcome::Deferred));
    };
    if main_now == base {
        if wd.state.catch_up_error.take().is_some() {
            wd.save()?;
        }
        return Ok(or_brought(CatchUpOutcome::Deferred));
    }
    let head = wd.head()?;
    if on_main && !main_branch_ready(store, wd, &main_ref, &head, &main_now)? {
        return Ok(or_brought(CatchUpOutcome::Deferred));
    }
    // Its landing is actively being worked on in the queue. The command that
    // asked for it takes main in when that is done, or the next one run here does.
    if let Some(change) = &wd.state.change {
        let st = ask(store, json!({"op": "status", "change": change}))?;
        let state = st["queue"]["state"].as_str().unwrap_or("");
        if aigit_core::queue::WORKED_ON.contains(&state) {
            return Ok(or_brought(CatchUpOutcome::Deferred));
        }
    }
    apply_catch_up(store, wd, &base, &head, on_main, expected, progressed)
}

fn apply_catch_up(
    store: &Store,
    wd: &mut WorkDir,
    base: &str,
    head: &str,
    on_main: bool,
    expected: Option<&str>,
    progressed: bool,
) -> Result<CatchUpOutcome> {
    let or_brought = |other: CatchUpOutcome| {
        if progressed {
            CatchUpOutcome::Brought
        } else {
            other
        }
    };
    let had_trust = wd.state.index.is_some();
    let tree = wd.snapshot()?;
    let m = ask(
        store,
        json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
    )?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if main == base {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_brought(CatchUpOutcome::Deferred));
    }
    if !strings(&m["conflicts"]).is_empty() {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_brought(CatchUpOutcome::Blocked(None)));
    }
    // The files that would be written, and the files changed here.
    let written = store.changed_paths(&tree, &merged)?;
    let own: HashSet<String> = store
        .changed_paths(&text(&m["base_tree"]), &tree)?
        .into_iter()
        .collect();
    if written.iter().any(|path| own.contains(path)) {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_brought(CatchUpOutcome::Blocked(None)));
    }
    if on_main && !main_branch_ready(store, wd, &branch_ref(store), head, &main)? {
        restore_trust(wd, had_trust, &tree, head, base)?;
        return Ok(or_brought(CatchUpOutcome::Deferred));
    }
    // Written by a program from outside (`follow.rs`): the same decision,
    // another hand.
    if let Some(line) = wd.follow_command()? {
        let run = Following {
            main,
            base: base.to_string(),
            head: head.to_string(),
            from: tree,
            to: merged,
        };
        return if wd.follow_by(store, &line, run, expected)? {
            Ok(CatchUpOutcome::Brought)
        } else {
            Ok(or_brought(CatchUpOutcome::Blocked(
                wd.state.catch_up_error.clone(),
            )))
        };
    }
    match wd.apply(&tree, &merged) {
        // Ignored file in the way is a persistent block; concurrent file edit is transient.
        Err(e) if e.code == "changed" && e.data["ignored"].is_array() => {
            return Ok(or_brought(CatchUpOutcome::Blocked(Some(e.message))));
        }
        Err(e) if e.code == "changed" => return Ok(or_brought(CatchUpOutcome::Deferred)),
        other => other?,
    }
    wd.merging_in(main.clone())?;
    let moved = wd.taken_in(store, &merged, &main, base, expected)?;
    Ok(if moved || progressed {
        CatchUpOutcome::Brought
    } else {
        CatchUpOutcome::Deferred
    })
}
