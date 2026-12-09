//! Aligning `refs/aigit/main` and the mirrored `aigit.main` branch:
//! taking git commits from the branch into main (`take_in`), and bringing
//! the branch forward to follow main (`follow`).
//!
//! Global lock order across the whole CLI is strictly:
//! `aigit-work.lock -> branch.lock -> SQLite write`.
//! When `aigit.main` is checked out in a work directory, `align` drops
//! `branch.lock` after reading `(dir, name)`, acquires `aigit-work.lock` first,
//! and only then re-acquires `branch.lock` for the fast-forward check/move.
//! Enlisted-directory `catch_up` always runs outside `branch.lock` and moves
//! `refs/heads/<main>` through the single atomic primitive `move_branch_ref`.
use super::branch::{
    branch_at, branch_lock, branch_ref, checked_out, follows, forget_note, note_for, remember,
    seen_key, set_note,
};
use crate::githook::journal;
use crate::workdir::spread::{
    CatchUpOutcome, SPREAD_SEEN, catch_up_outcome, owe_spread, spread_owed,
};
use crate::workdir::{FOLLOW_KEY, TryOpen, WorkDir, after_main_checkout_ff, git_busy};
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, now, test_pause};
use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

/// A commit on main that has both in it: main first, so that main's own
/// line (the first parents, where the landings are) goes on unbroken.
fn join(store: &Store, tree: &str, main: &str, branch: &str) -> Result<String> {
    let message = format!("aigit: 并入分支 {} 上的提交\n", store.main_branch);
    let who = store.git.ident();
    store
        .git
        .commit_tree(tree, &[main, branch], &message, &who, now())
}

/// Both have moved. The tree with both sides in it, or `None` when a
/// program cannot join them; that is noted, and told once.
fn merge(store: &Store, main: &str, branch: &str) -> Result<Option<String>> {
    let git = &store.git;
    let Some(base) = git.merge_base(main, branch)? else {
        set_note(store, (main, branch), "unrelated", &[], "")?;
        return Ok(None);
    };
    let (base, ours, theirs) = (
        git.tree_of(&base)?,
        git.tree_of(main)?,
        git.tree_of(branch)?,
    );
    let merged = store.merge3(&base, &ours, &theirs)?;
    if merged.clean() {
        return Ok(Some(merged.tree));
    }
    set_note(store, (main, branch), "conflict", &merged.conflicts, "")?;
    Ok(None)
}

/// Outcome of `take_in`, carrying the `refs/aigit/main` commit just read so
/// `align` avoids a redundant `ref_commit(MAIN)` lookup on the hot path (L3).
struct Looked {
    main: Option<String>,
    behind: Option<(String, String)>,
    moved: bool,
}

/// Git's side: bring into main what the branch has got since the two were
/// last level. Returns current `main`, `(main, branch)` when the branch is
/// behind, and whether `take_in` moved `refs/aigit/main`.
fn take_in(store: &Store) -> Result<Looked> {
    let git = &store.git;
    let mut moved = false;
    let mut last_main = None;
    // Main is moved only from where it was read. If someone else has moved
    // it meanwhile, look again.
    for _ in 0..4 {
        // What is remembered is read first and the branch last. It is
        // written when the branch has been brought to main, and nothing of
        // ours ever takes the branch back; so a branch found, by a later
        // read, off the main that is remembered was put there by git.
        let seen = store.meta(&seen_key(store))?;
        let seen = seen.as_deref();
        test_pause("look");
        // No main yet: whoever needs it starts it where the branch is.
        let Some(main) = git.ref_commit(MAIN)? else {
            return Ok(Looked {
                main: None,
                behind: None,
                moved,
            });
        };
        last_main = Some(main.clone());
        let Some(branch) = branch_at(store)? else {
            return Ok(Looked {
                main: Some(main),
                behind: None,
                moved,
            });
        };
        if main == branch {
            remember(store, seen, &branch)?;
            forget_note(store)?;
            return Ok(Looked {
                main: Some(main),
                behind: None,
                moved,
            });
        }
        if seen == Some(branch.as_str()) {
            return Ok(Looked {
                main: Some(main.clone()),
                behind: Some((main, branch)),
                moved,
            });
        }
        let to = if git.is_ancestor(&main, &branch)? {
            if git.is_first_parent_ancestor(&main, &branch)? {
                branch.clone()
            } else {
                join(store, &git.tree_of(&branch)?, &main, &branch)?
            }
        } else if seen == Some(main.as_str()) {
            // Only git has moved, and not forward: a reset, an amend, a
            // rebase. Main is what the branch is now.
            branch.clone()
        } else if git.is_ancestor(&branch, &main)? {
            // Git has put the branch on something main already has.
            remember(store, seen, &branch)?;
            return Ok(Looked {
                main: Some(main.clone()),
                behind: Some((main, branch)),
                moved,
            });
        } else {
            if note_for(store, &main, &branch).is_some() {
                return Ok(Looked {
                    main: Some(main),
                    behind: None,
                    moved,
                });
            }
            match merge(store, &main, &branch)? {
                Some(tree) => join(store, &tree, &main, &branch)?,
                None => {
                    return Ok(Looked {
                        main: Some(main),
                        behind: None,
                        moved,
                    });
                }
            }
        };
        if git.update_ref(MAIN, &to, Some(&main))? {
            remember(store, seen, &branch)?;
            store.reconcile()?;
            last_main = Some(to);
            moved = true;
        }
    }
    Ok(Looked {
        main: last_main,
        behind: None,
        moved,
    })
}

/// Whether git is half way through something that writes the branch when
/// it is done, in a work tree that is off the branch meanwhile: a rebase or
/// a bisect begun on it.
fn in_use(common: &Path, name: &str, short: &str) -> Option<&'static str> {
    let mut dirs = vec![common.to_path_buf()];
    if let Ok(more) = fs::read_dir(common.join("worktrees")) {
        dirs.extend(more.flatten().map(|entry| entry.path()));
    }
    let says = |file: PathBuf, what: &str| {
        fs::read_to_string(file).is_ok_and(|text| text.lines().any(|line| line.trim() == what))
    };
    for dir in dirs {
        let rebase = ["rebase-merge/head-name", "rebase-apply/head-name"];
        if rebase.iter().any(|file| says(dir.join(file), name)) {
            return Some("rebase");
        }
        let along = fs::read_to_string(dir.join("rebase-merge/update-refs")).unwrap_or_default();
        if along.lines().any(|line| line.trim() == name) {
            return Some("rebase");
        }
        if says(dir.join("BISECT_START"), short) {
            return Some("bisect");
        }
    }
    None
}

/// The branch is checked out nowhere: only the ref has to move. Caller holds `branch.lock`.
fn forward_ref_locked(store: &Store, name: &str, main: &str, branch: &str) -> Result<()> {
    if let Some(what) = in_use(&store.git.common, name, &store.main_branch) {
        let why = format!("有目录正在这个分支上做 git {what}，做完之前不动它");
        return set_note(store, (main, branch), "blocked", &[], &why);
    }
    // From where it was read: a push that arrived meanwhile is not lost.
    match store
        .git
        .update_ref_msg(name, main, Some(branch), Some("aigit: follow main"))
    {
        Ok(true) => {
            remember(store, Some(branch), main)?;
            forget_note(store)
        }
        Ok(false) => Ok(()),
        Err(e) => {
            let detail = e.data["detail"].as_str().unwrap_or(e.message.as_str());
            let why = format!("git 没有让它前进：{detail}");
            set_note(store, (main, branch), "blocked", &[], &why)
        }
    }
}

/// Record `spread_owed` when `refs/aigit/main` moved ahead of `spread_seen`
/// (either via `take_in` or externally via `op:advance` / `update-ref`),
/// without guessing from `behind` or `last_main` (M10). On the hot path
/// (`spread_seen == main`) this is one `meta` lookup and zero extra queries (L3).
/// External non-fast-forward hand-rewrites of `refs/aigit/main` do not owe
/// `spread` so idle workdirs are not given unsolicited merge commits (L3).
fn maybe_owe_spread(
    store: &Store,
    after_batch: bool,
    looked: &Looked,
    spread: &Cell<bool>,
) -> Result<()> {
    if after_batch {
        return Ok(());
    }
    if looked.moved {
        let _ = owe_spread(store);
        spread.set(true);
        return Ok(());
    }
    let Some(cur_main) = looked.main.as_deref() else {
        return Ok(());
    };
    let prev_spread = store.meta(SPREAD_SEEN)?;
    if prev_spread.as_deref() == Some(cur_main) {
        return Ok(());
    }
    let forward = prev_spread
        .as_deref()
        .is_none_or(|prev| store.git.is_ancestor(prev, cur_main).unwrap_or(false));
    if forward && !store.has_queue_work()? && !spread_owed(store) {
        let _ = owe_spread(store);
        spread.set(true);
    }
    Ok(())
}

enum FfStep {
    Done,
    FastForwarded {
        main: String,
        from: String,
    },
    TryCatchUp {
        main: String,
        branch: String,
        why: String,
    },
}

/// Hard-block reasons that prevent moving a checked-out main branch even when enlisted.
fn hard_midway_reason(wd: &WorkDir, enlisted: bool) -> Option<String> {
    if let Some(what) = git_busy(&wd.gitdir) {
        return Some(format!(" git 的 {what} 还没做完"));
    }
    if !wd.state.unresolved.is_empty() {
        return Some("并入主干做到一半，在那里运行 aigit sync 把它做完".to_string());
    }
    if !enlisted {
        return wd.midway();
    }
    None
}

/// Phase 2a: caller already holds `aigit-work.lock` on `wd`. Acquires `branch.lock`
/// (preserving strict lock order `aigit-work.lock -> branch.lock`), re-checks state,
/// tries `git merge --ff-only`, and releases `branch.lock` before returning.
fn try_ff_in_branch_lock(
    store: &Store,
    wd: &WorkDir,
    dir: &Path,
    name: &str,
    enlisted: bool,
    by_program: bool,
    after_batch: bool,
) -> Result<FfStep> {
    let Some(_turn) = branch_lock(store, after_batch)? else {
        return Ok(FfStep::Done);
    };
    journal::recover(store)?;
    let seen = store.meta(&seen_key(store))?;
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(FfStep::Done);
    };
    let Some(branch) = branch_at(store)? else {
        return Ok(FfStep::Done);
    };
    if main == branch || seen.as_deref() != Some(branch.as_str()) {
        return Ok(FfStep::Done);
    }
    if !after_batch && (store.has_queue_work()? || note_for(store, &main, &branch).is_some()) {
        return Ok(FfStep::Done);
    }
    if !store.git.is_ancestor(&branch, &main)? {
        let why = "主干被直接挪到了这个分支没有的位置，而分支只会被往前带。要让分支过去，在检出它的目录里运行 git reset --keep aigit/main";
        set_note(store, (&main, &branch), "blocked", &[], why)?;
        return Ok(FfStep::Done);
    }
    let shown = dir.display();
    if let Some(what) = hard_midway_reason(wd, enlisted) {
        let why = format!("检出它的目录 {shown} 里{what}");
        set_note(store, (&main, &branch), "blocked", &[], &why)?;
        return Ok(FfStep::Done);
    }
    test_pause("follow_checked_out");
    wd.refresh_position();
    if wd.branch().ok().flatten().as_deref() != Some(name)
        || wd.head().ok().as_deref() != Some(branch.as_str())
    {
        return Ok(FfStep::Done);
    }
    test_pause("follow_merge");
    // Skip `git merge --ff-only` when `aigit.followCommand` writes the files,
    // or when an enlisted checkout has a pending `following`/`merging` recovery.
    let skip_ff =
        by_program || (enlisted && (wd.state.following.is_some() || wd.state.merging.is_some()));
    let out = if skip_ff {
        None
    } else {
        let ask = [
            "-c",
            "maintenance.auto=false",
            "merge",
            "--ff-only",
            "--no-overwrite-ignore",
            "--no-autostash",
            "--no-edit",
            "--no-verify-signatures",
            "-q",
            &main,
        ];
        Some(wd.git.exec(&ask, &[("GIT_REFLOG_ACTION", "aigit")], None)?)
    };
    if out.as_ref().is_some_and(|out| out.code == 0) {
        if branch_at(store)?.as_deref() != Some(main.as_str()) {
            return Ok(FfStep::Done);
        }
        remember(store, seen.as_deref(), &main)?;
        forget_note(store)?;
        return Ok(FfStep::FastForwarded { main, from: branch });
    }
    // S1: Re-check branch and worktree HEAD immediately after `merge --ff-only`
    // failed, clearing cached `wd.at` so a concurrent `git switch`, `git commit`,
    // or `git reset` in the `merge` window is never mistaken for a blocked ff-only.
    wd.refresh_position();
    if branch_at(store)?.as_deref() != Some(branch.as_str())
        || wd.branch().ok().flatten().as_deref() != Some(name)
        || wd.head().ok().as_deref() != Some(branch.as_str())
    {
        return Ok(FfStep::Done);
    }
    let said: String = match &out {
        Some(out) => out.stderr.trim().chars().take(600).collect(),
        None => format!("这个目录的文件由 {FOLLOW_KEY} 写，那里没能并上"),
    };
    let why = format!(
        "git 没有让检出它的目录 {shown} 前进（多半是那里有没提交的改动挡着）。在那里运行 aigit sync 可以把主干并进去。git 的原话：{said}"
    );
    if !enlisted {
        set_note(store, (&main, &branch), "blocked", &[], &why)?;
        return Ok(FfStep::Done);
    }
    Ok(FfStep::TryCatchUp { main, branch, why })
}

fn note_blocked_if_unchanged(
    store: &Store,
    main: &str,
    branch: &str,
    why: &str,
    after_batch: bool,
) -> Result<()> {
    let Some(_turn) = branch_lock(store, after_batch)? else {
        return Ok(());
    };
    if store.git.ref_commit(MAIN)?.as_deref() == Some(main)
        && branch_at(store)?.as_deref() == Some(branch)
    {
        set_note(store, (main, branch), "blocked", &[], why)?;
    }
    Ok(())
}

/// Phase 2: bring a checked-out `aigit.main` work directory forward.
/// Acquires `aigit-work.lock` FIRST, then `branch.lock` (global lock order),
/// and runs enlisted `catch_up` / change-closing outside `branch.lock`.
/// Returns `Some(dir)` when an enlisted main checkout was brought forward (M8).
fn follow_checked_out(
    store: &Store,
    dir: &Path,
    name: &str,
    after_batch: bool,
) -> Result<Option<PathBuf>> {
    let TryOpen::Free(mut wd) = WorkDir::open_if_free(store, dir)? else {
        return Ok(None);
    };
    let enlisted = wd.is_enlisted();
    let by_program = wd.follow_command()?.is_some();
    let step = try_ff_in_branch_lock(store, &wd, dir, name, enlisted, by_program, after_batch)?;
    // `branch.lock` is now released; we still hold `aigit-work.lock`.
    match step {
        FfStep::Done => Ok(None),
        FfStep::FastForwarded { main, from } => {
            if !enlisted {
                return Ok(None);
            }
            wd.refresh_position();
            if let Err(e) = after_main_checkout_ff(store, &mut wd, &from, &main) {
                wd.state.catch_up_error = Some(e.message);
                let _ = wd.save();
            }
            Ok(Some(dir.to_path_buf()))
        }
        FfStep::TryCatchUp { main, branch, why } => {
            match catch_up_outcome(store, &mut wd, Some(name)) {
                Ok(CatchUpOutcome::Brought) => Ok(Some(dir.to_path_buf())),
                Ok(CatchUpOutcome::Deferred) => Ok(None),
                Ok(CatchUpOutcome::Blocked(custom)) => {
                    let note_why = custom.unwrap_or(why);
                    note_blocked_if_unchanged(store, &main, &branch, &note_why, after_batch)?;
                    Ok(None)
                }
                Err(e) => {
                    let transient = matches!(e.code, "busy" | "worktree_missing");
                    wd.state.catch_up_error = Some(e.message);
                    let _ = wd.save();
                    if !transient {
                        note_blocked_if_unchanged(store, &main, &branch, &why, after_batch)?;
                    }
                    Ok(None)
                }
            }
        }
    }
}

/// Make the two level, as far as that can be done by a program. Run when a
/// command starts, and (`after_batch`) by the queue runner each time it has
/// worked the queue through. Returns `Some(dir)` when an enlisted main
/// checkout was brought forward, so `queue run` can include it in `brought`.
pub fn align(store: &Store, after_batch: bool, spread: &Cell<bool>) -> Result<Option<PathBuf>> {
    let checked = {
        let Some(_turn) = branch_lock(store, after_batch)? else {
            return Ok(None);
        };
        journal::recover(store)?;
        let looked = take_in(store)?;
        if !follows(store) {
            return Ok(None);
        }
        maybe_owe_spread(store, after_batch, &looked, spread)?;
        let Some((main, branch)) = looked.behind else {
            return Ok(None);
        };
        if !after_batch && (store.has_queue_work()? || note_for(store, &main, &branch).is_some()) {
            return Ok(None);
        }
        // Forward only. A main that was put somewhere else by hand has left
        // commits of the branch behind, and those are not ours to drop.
        if !store.git.is_ancestor(&branch, &main)? {
            let why = "主干被直接挪到了这个分支没有的位置，而分支只会被往前带。要让分支过去，在检出它的目录里运行 git reset --keep aigit/main";
            set_note(store, (&main, &branch), "blocked", &[], why)?;
            return Ok(None);
        }
        test_pause("follow");
        let name = branch_ref(store);
        let Some(dir) = checked_out(store, &name)? else {
            forward_ref_locked(store, &name, &main, &branch)?;
            return Ok(None);
        };
        // Checked out in `dir`: release `branch.lock` before taking `aigit-work.lock`.
        (dir, name)
    };
    follow_checked_out(store, &checked.0, &checked.1, after_batch)
}
