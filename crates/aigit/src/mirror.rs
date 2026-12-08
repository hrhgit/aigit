//! The branch `main` and main are two copies of one thing, kept level.
//!
//! Main is the center's own ref (`refs/aigit/main`); the branch named by
//! `aigit.main` is the one plain git works on. Git is not watched. What it
//! did is looked at when a command of ours starts, and what landings did is
//! carried to the branch when the queue has been worked through.
//!
//! Where the branch was when the two were last level is remembered. That
//! says who has moved since:
//!
//! - only main (landings): the branch is brought forward, where git lets it;
//! - only the branch (commit, pull, reset, amend): main goes where it is;
//! - both: main gets a merge commit that joins them. If they conflict,
//!   nothing is changed and it is said; whoever works on the branch settles
//!   it there with git.
//!
//! The work directories follow main as well (`spread`): when the queue has
//! been worked through, main is brought into every directory aigit has
//! been put to work in and nobody is at work in just then, as far as that
//! writes no file changed there.
//!
//! None of this is kernel: the kernel moves main and knows of no branch
//! and of no work directory.
use crate::workdir::{self, WorkDir};
use aigit_core::error::Result;
use aigit_core::queue;
use aigit_core::store::{MAIN, Store, event, meta_get, meta_set, now, test_pause, usable_dir};
use serde_json::{Value, json};
use std::cell::Cell;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where the branch was when it and main were last level. Kept per branch:
/// what is remembered of one says nothing of another that `aigit.main` is
/// made to name later.
const SEEN: &str = "branch_seen";
/// What was found for one pair of positions, so that it is neither worked
/// out nor told again until one of the two moves.
const NOTE: &str = "branch_note";
/// One program at a time looks at the branch and moves it (`align`).
const LOCK: &str = "branch.lock";
/// Main as it was when the work directories were last gone through.
const SPREAD: &str = "spread_seen";
/// One program at a time goes through them.
const SPREAD_LOCK: &str = "spread.lock";
/// A command found running in a work directory is waited for this long,
/// once the other directories are done. Commands are short, and the one
/// likeliest to be found running is the `land` that has just been told
/// its landing is in.
const PATIENCE: Duration = Duration::from_secs(2);

fn branch_ref(store: &Store) -> String {
    format!("refs/heads/{}", store.main_branch)
}

pub(crate) fn seen_key(store: &Store) -> String {
    format!("{SEEN}:{}", store.main_branch)
}

/// Where the branch is. `None`: there is none; then there is nothing to
/// keep level. A branch that is a symbolic ref is an error (`bad_ref`), as
/// it is for main: to move it would be to move what it points at.
fn branch_at(store: &Store) -> Result<Option<String>> {
    store.git.ref_commit(&branch_ref(store))
}

fn note(store: &Store) -> Option<Value> {
    let text = store.meta(NOTE).ok().flatten()?;
    serde_json::from_str(&text).ok()
}

/// The note, if it is about this branch and exactly these two positions.
/// (`aigit.main` may have been made to name another branch since it was
/// written: what held that one back says nothing of this one, even at the
/// same commit.)
fn note_for(store: &Store, main: &str, branch: &str) -> Option<Value> {
    let name = store.main_branch.as_str();
    note(store).filter(|n| n["name"] == name && n["main"] == main && n["branch"] == branch)
}

/// `kind`: `conflict` and `unrelated` (the two cannot be joined by a
/// program), or `blocked` (git would not bring the branch forward).
fn set_note(
    store: &Store,
    (main, branch): (&str, &str),
    kind: &str,
    paths: &[String],
    why: &str,
) -> Result<()> {
    // That the branch cannot stay level is told once for one position of the
    // branch, however often main moves meanwhile.
    let name = store.main_branch.as_str();
    let prev = note(store);
    let same = prev
        .as_ref()
        .filter(|n| n["name"] == name && n["kind"] == kind && n["branch"] == branch);
    let told = same.is_some();
    let since = same.and_then(|n| n["since"].as_i64()).unwrap_or_else(now);
    let value = json!({
        "name": name, "main": main, "branch": branch, "kind": kind,
        "paths": paths, "why": why, "since": since,
    });
    store.write(|db| {
        if !told {
            let mut data =
                json!({"name": name, "at": branch, "main": main, "kind": kind, "paths": paths});
            if !why.is_empty() {
                data["why"] = json!(why);
            }
            event(db, "branch_apart", None, data)?;
        }
        meta_set(db, NOTE, &value.to_string())
    })
}

fn forget_note(store: &Store) -> Result<()> {
    if store.meta(NOTE)?.is_some_and(|n| !n.is_empty()) {
        store.write(|db| meta_set(db, NOTE, ""))?;
    }
    Ok(())
}

/// The two are level with the branch at `at`. Written only if nobody has
/// written since `was` was read: of two commands, the one that looked
/// earlier must not put back what it saw.
fn remember(store: &Store, was: Option<&str>, at: &str) -> Result<()> {
    if was == Some(at) {
        return Ok(());
    }
    test_pause("seen");
    let key = seen_key(store);
    store.write(|db| {
        if meta_get(db, &key)?.as_deref() == was {
            meta_set(db, &key, at)?;
        }
        Ok(())
    })
}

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

/// The repository's work trees and the branch each is on, as git lists
/// them. Left out: the repository itself when it is bare, and a work tree
/// whose directory is gone (git says it can be pruned), unless it is locked:
/// that is how one on a disk that is not always there is marked.
pub(crate) fn worktrees(store: &Store) -> Result<Vec<(String, Option<String>)>> {
    let listed = store.git.run(&["worktree", "list", "--porcelain", "-z"])?;
    let mut found = vec![];
    // A group of lines for each work tree, and an empty line after it.
    for group in listed.split("\0\0") {
        let lines: Vec<&str> = group.split('\0').collect();
        let has = |word: &str| {
            lines
                .iter()
                .any(|line| line.split(' ').next() == Some(word))
        };
        let Some(path) = lines.iter().find_map(|line| line.strip_prefix("worktree ")) else {
            continue;
        };
        if has("bare") || (has("prunable") && !has("locked")) {
            continue;
        }
        let branch = lines.iter().find_map(|line| line.strip_prefix("branch "));
        found.push((path.to_string(), branch.map(str::to_string)));
    }
    Ok(found)
}

/// The work tree that has the branch checked out, if any.
fn checked_out(store: &Store, name: &str) -> Result<Option<PathBuf>> {
    let on = |(_, branch): &(String, Option<String>)| branch.as_deref() == Some(name);
    let found = worktrees(store)?.into_iter().find(on);
    found.map(|(dir, _)| usable_dir(&dir)).transpose()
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
    let note = "aigit: follow main";
    let ask = ["update-ref", "--no-deref", "-m", note, name, main, branch];
    let out = store.git.exec(&ask, &[], None)?;
    if out.code == 0 {
        return Ok(Followed::Yes(main.to_string()));
    }
    if branch_at(store)?.as_deref() != Some(branch) {
        return Ok(Followed::Later);
    }
    let why = format!("git 没有让它前进：{}", out.stderr.trim());
    Ok(Followed::No(why))
}

/// The branch's lock: waited for, or (`wait` false) only if it is free.
pub(crate) fn branch_lock(store: &Store, wait: bool) -> Result<Option<File>> {
    let lock = workdir::lock_at(&store.dir.join(LOCK))?;
    if wait {
        lock.lock()?;
    } else if lock.try_lock().is_err() {
        return Ok(None);
    }
    Ok(Some(lock))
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
        && workdir::catch_up_in_branch_lock(store, &mut wd).unwrap_or(false)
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
        None => format!("这个目录的文件由 {} 写，那里没能并上", workdir::FOLLOW_KEY),
    };
    let why = format!(
        "git 没有让检出它的目录 {shown} 前进（多半是那里有没提交的改动挡着）。在那里运行 aigit sync 可以把主干并进去。git 的原话：{said}"
    );
    Ok(Followed::No(why))
}

/// `aigit.follow`: whether landings are carried to the branch. On unless
/// set to something that says no. What git did to the branch is taken into
/// main either way.
fn follows(store: &Store) -> bool {
    workdir::flag(&store.git, "aigit.follow", true)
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
    crate::mainhook::recover(store)?;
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
            let ahead_of_spread = store.meta(SPREAD)?.as_deref() != Some(cur_main.as_str());
            let external_move =
                behind.is_some() || store.meta("last_main")?.as_deref() != Some(cur_main.as_str());
            if ahead_of_spread
                && external_move
                && !queue::has_work(&store.db)?
                && !spread_owed(store)
            {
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
    if !after_batch && (queue::has_work(&store.db)? || note_for(store, &main, &branch).is_some()) {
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

/// Sync `branch_seen:<main_branch>` and clear `branch_note` after a workdir
/// command (`finalize` / `abandon`) moved the checked-out `aigit.main` branch
/// to a commit on `refs/aigit/main`'s history. No-op for any other branch.
pub(crate) fn note_branch_moved(store: &Store, branch: Option<&str>, new_head: &str) -> Result<()> {
    if branch != Some(branch_ref(store).as_str()) {
        return Ok(());
    }
    let Some(_turn) = branch_lock(store, true)? else {
        return Ok(());
    };
    let seen = store.meta(&seen_key(store))?;
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(());
    };
    if branch_at(store)?.as_deref() != Some(new_head) {
        return Ok(());
    }
    if main == new_head || store.git.is_ancestor(new_head, &main)? {
        remember(store, seen.as_deref(), new_head)?;
        forget_note(store)?;
    }
    Ok(())
}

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
    store.write(|db| {
        let prev_gen = aigit_core::store::meta_get(db, OWED_GEN)?
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let prev_owed = aigit_core::store::meta_get(db, OWED)?
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let next = prev_gen.max(prev_owed) + 1;
        let text = next.to_string();
        meta_set(db, OWED_GEN, &text)?;
        meta_set(db, OWED, &text)
    })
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
    store.write(|db| {
        if aigit_core::store::meta_get(db, OWED)?.as_deref() != Some(token) {
            return Ok(());
        }
        if queue::has_work(db)? {
            return Ok(());
        }
        if follow
            && let Some(main) = current_main.as_deref()
            && aigit_core::store::meta_get(db, SPREAD)?.as_deref() != Some(main)
        {
            return Ok(());
        }
        meta_set(db, OWED, "")
    })
}

/// Bring main into one work directory. `None`: a command or a concurrent git
/// ref/index update is busy there (`spread` retries within `PATIENCE`).
/// Non-transient errors are recorded in that directory's own `catch_up_error`
/// state instead of leaking onto the current command's stderr.
fn carry(store: &Store, dir: &Path) -> Option<bool> {
    let mut wd = match WorkDir::open_if_free(store, dir) {
        Ok(None) => return None,
        Ok(Some(wd)) => wd,
        Err(_) => return Some(false),
    };
    match workdir::catch_up(store, &mut wd) {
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
/// in (`workdir::catch_up`). Returns the directories it was brought into.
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
        let seen = store.meta(SPREAD)?;
        Ok(main.filter(|main| seen.as_deref() != Some(main.as_str())))
    };
    if !follows(store) || due()?.is_none() {
        return Ok(vec![]);
    }
    let _lock = workdir::lock_file(&store.dir.join(SPREAD_LOCK))?;
    let Some(main) = due()? else {
        return Ok(vec![]);
    };
    test_pause("spread");
    let mut brought = vec![];
    let mut busy: Vec<PathBuf> = worktrees(store)?
        .into_iter()
        .filter_map(|(dir, _)| usable_dir(&dir).ok())
        .filter(|dir| WorkDir::is_ours(store, dir))
        .collect();
    // All of them once; then, for `PATIENCE`, those a command was running in.
    let mut until = None;
    while !busy.is_empty() && until.is_none_or(|until| Instant::now() < until) {
        if until.is_some() {
            std::thread::sleep(Duration::from_millis(20));
        }
        busy.retain(|dir| {
            let carried = carry(store, dir);
            if carried == Some(true) {
                brought.push(dir.to_string_lossy().into_owned());
            }
            carried.is_none()
        });
        until.get_or_insert_with(|| Instant::now() + PATIENCE);
    }
    store.write(|db| meta_set(db, SPREAD, &main))?;
    Ok(brought)
}

/// How the two stand, for reports. Changes nothing.
///
/// `state`: `level`; `behind` (main has more, and the branch has yet to be
/// brought forward); `apart` (the branch has commits main lacks: nobody has
/// looked yet, or main was put elsewhere by hand); `conflict` (each has
/// commits the other lacks, and they conflict in `paths`); `unrelated` (no
/// common history); `none` (there is no such branch); `bad_ref` (it is a
/// symbolic ref, and is left alone). `why`: what git said when it would not
/// bring the branch forward, or what is wrong with the branch.
pub fn state(store: &Store) -> Result<Value> {
    let mut said = json!({"branch": store.main_branch, "follow": follows(store), "state": "none"});
    let branch = match branch_at(store) {
        Ok(Some(branch)) => branch,
        Ok(None) => return Ok(said),
        // Said, not failed: the command that asks has done its own work.
        Err(e) if e.code == "bad_ref" => {
            said["state"] = json!("bad_ref");
            said["why"] = json!(e.message);
            return Ok(said);
        }
        Err(e) => return Err(e),
    };
    let main = store.git.ref_commit(MAIN)?.unwrap_or_default();
    said["at"] = json!(branch);
    said["state"] = json!("level");
    if main == branch {
        return Ok(said);
    }
    let behind = store.git.is_ancestor(&branch, &main)?;
    said["state"] = json!(if behind { "behind" } else { "apart" });
    if let Some(note) = note_for(store, &main, &branch) {
        if let Some(kind) = note["kind"].as_str().filter(|kind| *kind != "blocked") {
            said["state"] = json!(kind);
        }
        said["paths"] = note["paths"].clone();
        said["why"] = note["why"].clone();
        if note["since"].is_i64() {
            said["since"] = note["since"].clone();
        }
    }
    Ok(said)
}

/// The work directories of ours, each with the open change being worked on in
/// it: for whoever has to find the directory that belongs to a change.
/// Read without holding any of them, checked against the center's open changes
/// so titles are filled and externally closed changes are not shown as active.
pub fn dirs(store: &Store) -> Result<Value> {
    let open = workdir::ask(store, json!({"op": "changes", "all": false}))?;
    let open_titles: std::collections::HashMap<String, String> = workdir::items(&open["changes"])
        .filter_map(|c| {
            let id = c["id"].as_str()?;
            let title = c["title"].as_str().unwrap_or("");
            Some((id.to_string(), title.to_string()))
        })
        .collect();
    let mut found = vec![];
    for (dir, branch) in worktrees(store)? {
        let Ok(path) = usable_dir(&dir) else {
            continue;
        };
        let Some(state) = WorkDir::glance(store, &path) else {
            continue;
        };
        let branch = branch.map(|name| name.trim_start_matches("refs/heads/").to_string());
        let (change, title, labels) = match state.change {
            Some(id) => match open_titles.get(&id) {
                Some(center_title) => {
                    let title = if !center_title.is_empty() {
                        Some(center_title.clone())
                    } else {
                        state.title
                    };
                    (Some(id), title, state.labels)
                }
                None => (None, None, Default::default()),
            },
            None => (None, state.title, state.labels),
        };
        found.push(json!({
            "dir": dir, "branch": branch, "change": change,
            "title": title, "labels": labels,
        }));
    }
    Ok(json!({"dirs": found}))
}
