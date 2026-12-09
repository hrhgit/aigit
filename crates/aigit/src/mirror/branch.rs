//! Leaf primitives for reading and locking the mirrored `aigit.main` branch
//! and listing repository worktrees. Has no dependency on `workdir` or `githook`.
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, lock_at, now, test_pause, try_take, usable_dir};
use serde_json::{Value, json};
use std::fs::File;
use std::path::PathBuf;

/// Where the branch was when it and main were last level. Kept per branch:
/// what is remembered of one says nothing of another that `aigit.main` is
/// made to name later.
const SEEN: &str = "branch_seen";
/// What was found for one pair of positions, so that it is neither worked
/// out nor told again until one of the two moves.
const NOTE: &str = "branch_note";
/// One program at a time looks at the branch and moves it (`align`).
const LOCK: &str = "branch.lock";

pub(crate) fn branch_ref(store: &Store) -> String {
    format!("refs/heads/{}", store.main_branch)
}

pub(crate) fn seen_key(store: &Store) -> String {
    format!("{SEEN}:{}", store.main_branch)
}

/// Where the branch is. `None`: there is none; then there is nothing to
/// keep level. A branch that is a symbolic ref is an error (`bad_ref`), as
/// it is for main: to move it would be to move what it points at.
pub(crate) fn branch_at(store: &Store) -> Result<Option<String>> {
    store.git.ref_commit(&branch_ref(store))
}

/// `aigit.follow`: whether landings are carried to the branch. On unless
/// set to something that says no. What git did to the branch is taken into
/// main either way.
pub(crate) fn follows(store: &Store) -> bool {
    store.git.config_bool("aigit.follow", true)
}

/// The branch's lock: waited for, or (`wait` false) only if it is free.
pub(crate) fn branch_lock(store: &Store, wait: bool) -> Result<Option<File>> {
    let lock = lock_at(&store.dir.join(LOCK))?;
    if wait {
        lock.lock()?;
    } else if !try_take(&lock)? {
        return Ok(None);
    }
    Ok(Some(lock))
}

fn note(store: &Store) -> Option<Value> {
    let text = store.meta(NOTE).ok().flatten()?;
    serde_json::from_str(&text).ok()
}

/// The note, if it is about this branch and exactly these two positions.
/// (`aigit.main` may have been made to name another branch since it was
/// written: what held that one back says nothing of this one, even at the
/// same commit.)
pub(crate) fn note_for(store: &Store, main: &str, branch: &str) -> Option<Value> {
    let name = store.main_branch.as_str();
    note(store).filter(|n| n["name"] == name && n["main"] == main && n["branch"] == branch)
}

/// `kind`: `conflict` and `unrelated` (the two cannot be joined by a
/// program), or `blocked` (git would not bring the branch forward).
pub(crate) fn set_note(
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
    let emit = (!told).then(|| {
        let mut data =
            json!({"name": name, "at": branch, "main": main, "kind": kind, "paths": paths});
        if !why.is_empty() {
            data["why"] = json!(why);
        }
        data
    });
    store.record_branch_apart(NOTE, &value.to_string(), emit)
}

pub(crate) fn forget_note(store: &Store) -> Result<()> {
    if store.meta(NOTE)?.is_some_and(|n| !n.is_empty()) {
        store.set_meta(NOTE, "")?;
    }
    Ok(())
}

/// The two are level with the branch at `at`. Written only if nobody has
/// written since `was` was read: of two commands, the one that looked
/// earlier must not put back what it saw.
pub(crate) fn remember(store: &Store, was: Option<&str>, at: &str) -> Result<()> {
    if was == Some(at) {
        return Ok(());
    }
    test_pause("seen");
    let key = seen_key(store);
    store.cas_meta(&key, was, at)?;
    Ok(())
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
pub(crate) fn checked_out(store: &Store, name: &str) -> Result<Option<PathBuf>> {
    let on = |(_, branch): &(String, Option<String>)| branch.as_deref() == Some(name);
    let found = worktrees(store)?.into_iter().find(on);
    found.map(|(dir, _)| usable_dir(&dir)).transpose()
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
