//! Aligning `refs/aigit/main` and the mirrored `aigit.main` branch:
//! taking git commits from the branch into main (`take_in`), and bringing
//! the branch forward to follow main (`follow`).
use super::branch::{
    branch_at, branch_lock, branch_ref, checked_out, follows, forget_note, note_for, remember,
    seen_key, set_note,
};
use crate::githook::journal;
use crate::workdir::spread::{SPREAD_SEEN, catch_up_in_branch_lock, owe_spread, spread_owed};
use crate::workdir::{FOLLOW_KEY, WorkDir};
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

/// Git's side: bring into main what the branch has got since the two were
/// last level. Returns `(main, branch)` when it is the branch that is behind.
/// `moved` is set when main was moved.
fn take_in(store: &Store, moved: &mut bool) -> Result<Option<(String, String)>> {
    let git = &store.git;
    // Main is moved only from where it was read. If someone else has moved
    // it meanwhile, look again.
    for _ in 0..4 {
        // What is remembered is read first and the branch last. It is
        // written when the branch has been brought to main, and nothing of
        // ours ever takes the branch back; so a branch found, by a later
        // read, off the main that is remembered was put there by git. Read
        // the other way round, the branch as it was before another command
        // brought it forward would pass for one that git had put back, and
        // main would be taken back to it.
        let seen = store.meta(&seen_key(store))?;
        let seen = seen.as_deref();
        test_pause("look");
        // No main yet: whoever needs it starts it where the branch is.
        let Some(main) = git.ref_commit(MAIN)? else {
            return Ok(None);
        };
        let Some(branch) = branch_at(store)? else {
            return Ok(None);
        };
        if main == branch {
            remember(store, seen, &branch)?;
            forget_note(store)?;
            return Ok(None);
        }
        if seen == Some(branch.as_str()) {
            return Ok(Some((main, branch))); // git has done nothing since
        }
        let to = if git.is_ancestor(&main, &branch)? {
            // The branch has all of main in it. Main goes there if that
            // continues its own line. If main is in there only through a
            // merge the other way round (the branch's own commits first),
            // going there would make those the line of main and take the
            // landings off it: a commit that has main first is put on top.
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
            return Ok(Some((main, branch)));
        } else {
            if note_for(store, &main, &branch).is_some() {
                return Ok(None); // looked at before, and nothing has moved
            }
            match merge(store, &main, &branch)? {
                Some(tree) => join(store, &tree, &main, &branch)?,
                None => return Ok(None),
            }
        };
        if git.update_ref(MAIN, &to, Some(&main))? {
            remember(store, seen, &branch)?;
            store.reconcile()?;
            *moved = true;
        }
    }
    Ok(None)
}

enum Followed {
    /// Brought forward to this commit (already on `refs/aigit/main`'s line).
    Yes(String),
    /// Someone else is at it, or something has moved meanwhile: next time.
    Later,
    /// Git would not, and why.
    No(String),
}

/// Whether git is half way through something that writes the branch when
/// it is done, in a work tree that is off the branch meanwhile: a rebase or
/// a bisect begun on it. (`git branch -f` refuses for the same reason. It
/// is not what moves the branch here because it moves it from wherever it
/// is, not from where we read it.)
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
        // Other branches a rebase moves along with the one it is on.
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

/// The branch is checked out nowhere: only the ref has to move.
fn forward_ref(store: &Store, name: &str, main: &str, branch: &str) -> Result<Followed> {
    if let Some(what) = in_use(&store.git.common, name, &store.main_branch) {
        let why = format!("有目录正在这个分支上做 git {what}，做完之前不动它");
        return Ok(Followed::No(why));
    }
    // From where it was read: a push that arrived meanwhile is not lost.
    match store
        .git
        .update_ref_msg(name, main, Some(branch), Some("aigit: follow main"))
    {
        Ok(true) => Ok(Followed::Yes(main.to_string())),
        Ok(false) => Ok(Followed::Later),
        Err(e) => {
            let detail = e.data["detail"].as_str().unwrap_or(e.message.as_str());
            Ok(Followed::No(format!("git 没有让它前进：{detail}")))
        }
    }
}

/// Our side: bring the branch forward from `branch` to `main`. The caller
/// holds the branch's lock.
fn follow(store: &Store, main: &str, branch: &str, after_batch: bool) -> Result<Followed> {
    // Forward only. A main that was put somewhere else by hand has left
    // commits of the branch behind, and those are not ours to drop.
    if !store.git.is_ancestor(branch, main)? {
        let why = "主干被直接挪到了这个分支没有的位置，而分支只会被往前带。要让分支过去，在检出它的目录里运行 git reset --keep aigit/main";
        return Ok(Followed::No(why.to_string()));
    }
    test_pause("follow");
    let name = branch_ref(store);
    let Some(dir) = checked_out(store, &name)? else {
        return forward_ref(store, &name, main, branch);
    };
    // The files there are moved the way a command of ours run there moves
    // them: holding the directory, and not while one is running in it.
    let Some(mut wd) = WorkDir::open_if_free(store, &dir)? else {
        return Ok(Followed::Later);
    };
    let shown = dir.display();
    if let Some(what) = wd.midway() {
        return Ok(Followed::No(format!("检出它的目录 {shown} 里{what}")));
    }
    test_pause("follow_checked_out");
    if wd.branch().ok().flatten().as_deref() != Some(name.as_str())
        || wd.head().ok().as_deref() != Some(branch)
    {
        return Ok(Followed::Later);
    }
    test_pause("follow_merge");
    // Git moves the files, its index and the branch together or not at all,
    // and from where the branch is by then: a commit made there meanwhile
    // makes it refuse. What is uncommitted there stays; if it is in the way,
    // git refuses too. So it does for a file it ignores, which left to
    // itself it would write over without a word.
    //
    // Without the upkeep git starts after a merge (`gc --auto`): where it
    // cannot be left running on its own (Windows) the merge waits for it,
    // and whoever waits for the queue waits too. As before, nothing of ours
    // starts upkeep of the repository.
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
        main,
    ];
    // A directory whose files a program writes (`aigit.followCommand`) is
    // not written by git either: only the way of `catch_up` below.
    let by_program = wd.follow_command()?.is_some();
    let out = match by_program {
        true => None,
        false => Some(wd.git.exec(&ask, &[("GIT_REFLOG_ACTION", "aigit")], None)?),
    };
    if out.as_ref().is_some_and(|out| out.code == 0) {
        if branch_at(store)?.as_deref() != Some(main) {
            return Ok(Followed::Later);
        }
        return Ok(Followed::Yes(main.to_string()));
    }
    // When the main checkout is an active aigit workdir whose own edit just
    // landed, `git merge --ff-only` refuses over the uncommitted file even
    // though `catch_up` can advance HEAD cleanly and auto-close the change
    // without touching local edits or emitting a spurious `branch_apart`.
    if after_batch
        && wd.is_enlisted()
        && catch_up_in_branch_lock(store, &mut wd).unwrap_or(false)
        && let Some(now_at) = branch_at(store)?
        && now_at != branch
        && store.git.is_ancestor(branch, &now_at)?
        && store
            .git
            .ref_commit(MAIN)?
            .as_deref()
            .is_some_and(|m| m == now_at || store.git.is_ancestor(&now_at, m).unwrap_or(false))
    {
        return Ok(Followed::Yes(now_at));
    }
    let said: String = match &out {
        Some(out) => out.stderr.trim().chars().take(600).collect(),
        None => format!("这个目录的文件由 {FOLLOW_KEY} 写，那里没能并上"),
    };
    let why = format!(
        "git 没有让检出它的目录 {shown} 前进（多半是那里有没提交的改动挡着）。在那里运行 aigit sync 可以把主干并进去。git 的原话：{said}"
    );
    Ok(Followed::No(why))
}

/// Make the two level, as far as that can be done by a program. Run when a
/// command starts, and (`after_batch`) by the queue runner each time it has
/// worked the queue through.
pub fn align(store: &Store, after_batch: bool, spread: &Cell<bool>) -> Result<()> {
    // One program at a time, from looking at what git did to the branch to
    // noting where the two are level: a branch another has just brought
    // forward, seen before that is noted, would pass for one git moved, and
    // main would be moved after it. A command that finds someone at it
    // leaves it to them; what git does meanwhile is looked at by the next
    // command. After a batch the runner waits its turn instead: whoever is
    // at it may be taking the branch to an older main, and once this runner
    // is gone nobody is left to take it to this one. It holds the queue no
    // longer, so landings go on meanwhile.
    let Some(_turn) = branch_lock(store, after_batch)? else {
        return Ok(());
    };
    journal::recover(store)?;
    let mut moved = false;
    let behind = take_in(store, &mut moved)?;
    if !follows(store) {
        return Ok(());
    }
    // Main has moved with no landing (from the branch or externally on
    // `refs/aigit/main`, e.g. `aigit-upstream` pulling server main). It is
    // the runner that takes main to the work directories (`spread`); after a
    // batch that is who we are. Persist `spread_owed` too so a crashed runner
    // does not lose catch-up.
    let mut need_spread = moved;
    if !after_batch && !need_spread {
        let cur_main = behind
            .as_ref()
            .map(|(m, _)| m.clone())
            .or_else(|| store.git.ref_commit(MAIN).ok().flatten());
        if let Some(cur_main) = cur_main {
            let ahead_of_spread = store.meta(SPREAD_SEEN)?.as_deref() != Some(cur_main.as_str());
            let external_move =
                behind.is_some() || store.meta("last_main")?.as_deref() != Some(cur_main.as_str());
            if ahead_of_spread && external_move && !store.has_queue_work()? && !spread_owed(store) {
                need_spread = true;
            }
        }
    }
    if need_spread && !after_batch {
        let _ = owe_spread(store);
        spread.set(true);
    }
    let Some((main, branch)) = behind else {
        return Ok(());
    };
    // A command leaves it to the runner while there is work for one: once
    // for many landings. And what git refused for these very positions is
    // not asked of it again by every command until one of the two moves.
    if !after_batch && (store.has_queue_work()? || note_for(store, &main, &branch).is_some()) {
        return Ok(());
    }
    let followed = follow(store, &main, &branch, after_batch);
    match followed.unwrap_or_else(|e| Followed::No(e.message)) {
        Followed::Yes(at) => {
            remember(store, Some(&branch), &at)?;
            forget_note(store)
        }
        Followed::Later => Ok(()),
        Followed::No(why) => set_note(store, (&main, &branch), "blocked", &[], &why),
    }
}
