//! Single entry point (`advance`) for every move of the mirrored `aigit.main` branch.
use super::state::{Note, finish_seen, set_note};
use crate::mainhook::journal::{self, PendingMove};
use crate::workdir::WorkDir;
use crate::workdir::apply::IndexReset;
use crate::workdir::worktree::{self, Location};
use aigit_core::RefUpdate;
use aigit_core::error::{Result, err};
use aigit_core::store::{MAIN, Store, failpoint, lock_at, test_pause, try_take};
use std::fs::File;

pub(crate) use super::state::{branch_ref, follows, seen_key};

/// One program at a time looks at the branch and moves it (`align` / `advance`).
const LOCK: &str = "branch.lock";

/// Who initiated the move of `refs/heads/<main>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    /// User-initiated (`sync`, `abandon`, `post-commit`, crash recovery):
    /// waits on `branch.lock` and is not restricted by `branch_seen`.
    User,
    /// Automatic follow (`align`, `spread`, `follow_by`):
    /// never blocks on `branch.lock`; requires `branch_seen == from` and strict
    /// fast-forward along `refs/aigit/main`.
    Follow,
}

/// How a checked-out worktree participates inside `branch.lock`.
pub(crate) enum Checkout<'a> {
    /// Update index and files with `git read-tree -m -u <from> <to>`, guarded by
    /// `locate`, double `<gitdir>/HEAD` check, `ignored_in_the_way`, and rollback.
    /// When `record_dirty_note` is `false` (enlisted main checkout), a local-edit
    /// `read-tree` block is returned as `Blocked { dirty: true }` without writing
    /// `branch_note` yet so the caller can attempt 3-way `catch_up` first.
    Worktree {
        wd: &'a WorkDir,
        journal: bool,
        record_dirty_note: bool,
    },
    /// Files were already updated; update index (`read-tree --reset <to_tree>`)
    /// inside `branch.lock`, guarded by double `<gitdir>/HEAD` check and rollback.
    IndexOnly(&'a WorkDir),
    /// Record a `Blocked` note inside `branch.lock` only if branch, `branch_seen`,
    /// `refs/aigit/main`, and `<gitdir>/HEAD` are all still at the expected commit.
    RecordBlocked {
        wd: &'a WorkDir,
        why: &'a str,
        dirty: bool,
        failed: bool,
    },
}

/// Parameters for the single `advance` entry point.
pub(crate) struct Advance<'a> {
    pub branch: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub checkout: Option<Checkout<'a>>,
    pub who: Who,
    /// Reflog message; must start with `"aigit: "` so power-cut recovery recognizes it.
    pub message: &'a str,
    /// Update `branch_seen` and clear `branch_note` after moving (`false` for
    /// `post-commit` / `journal::recover` so `align::take_in` ingests the commit).
    pub sync_seen: bool,
    /// Caller already holds `branch.lock` (e.g. `post_commit`, `journal`).
    pub lock_held: bool,
}

/// Result decided inside `branch.lock`; callers never re-read outside the lock to guess.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AdvanceOutcome {
    /// Branch ref moved from `from` to `to` (and checkout updated if requested).
    Advanced,
    /// Branch ref was already at `to` (before or via a concurrent writer).
    AlreadyThere,
    /// Branch ref, `HEAD`, `branch_seen`, or `refs/aigit/main` moved elsewhere.
    Moved { now: Option<String> },
    /// Blocked by local edits (`dirty: true`), or ignored files / `git_busy` / `branch_in_use`.
    Blocked { why: String, dirty: bool },
    /// `branch.lock`, ref `.lock`, or `index.lock` is busy right now: retry next round.
    Busy { detail: String },
}

/// Take `branch.lock` (blocking when `wait`, non-blocking otherwise).
pub(crate) fn branch_lock(store: &Store, wait: bool) -> Result<Option<File>> {
    let lock = lock_at(&store.dir.join(LOCK))?;
    if wait {
        lock.lock()?;
    } else if !try_take(&lock)? {
        return Ok(None);
    }
    Ok(Some(lock))
}

/// Single entry point for moving `refs/heads/<main>` (with optional checkout
/// update) inside `branch.lock`.
pub(crate) fn advance(store: &Store, req: Advance<'_>) -> Result<AdvanceOutcome> {
    let _turn = if req.lock_held {
        None
    } else {
        match branch_lock(store, req.who == Who::User)? {
            Some(lock) => Some(lock),
            None => {
                return Ok(AdvanceOutcome::Busy {
                    detail: "branch.lock 被别的命令占用".to_string(),
                });
            }
        }
    };

    let current = store.git.ref_commit(req.branch)?;
    let seen = store.meta(&seen_key(store))?;
    let main_now = store.git.ref_commit(MAIN)?;
    let on_main_line = main_now
        .as_deref()
        .is_some_and(|m| m == req.to || store.git.is_ancestor(req.to, m).unwrap_or(false));

    if req.from == req.to {
        return finish_same_commit(store, &req, current, seen.as_deref(), on_main_line);
    }
    if current.as_deref() == Some(req.to) && req.checkout.is_none() {
        if on_main_line {
            finish_seen(store, seen.as_deref(), req.to, req.sync_seen);
        }
        return Ok(AdvanceOutcome::AlreadyThere);
    }
    if current.as_deref() != Some(req.from) {
        return Ok(AdvanceOutcome::Moved { now: current });
    }
    if req.who == Who::Follow
        && (seen.as_deref() != Some(req.from)
            || !on_main_line
            || !store.git.is_ancestor(req.from, req.to)?)
    {
        return Ok(AdvanceOutcome::Moved { now: current });
    }

    match req.checkout {
        None => advance_ref_only(store, &req, seen.as_deref(), on_main_line),
        Some(Checkout::Worktree {
            wd,
            journal,
            record_dirty_note,
        }) => advance_worktree(
            store,
            &req,
            wd,
            journal,
            record_dirty_note,
            seen.as_deref(),
            on_main_line,
        ),
        Some(Checkout::IndexOnly(wd)) => {
            advance_index_only(store, &req, wd, seen.as_deref(), on_main_line)
        }
        Some(Checkout::RecordBlocked {
            wd,
            why,
            dirty,
            failed,
        }) => record_blocked_locked(store, &req, wd, why, dirty, failed, main_now.as_deref()),
    }
}

fn finish_same_commit(
    store: &Store,
    req: &Advance<'_>,
    current: Option<String>,
    seen: Option<&str>,
    on_main_line: bool,
) -> Result<AdvanceOutcome> {
    if current.as_deref() != Some(req.to) {
        return Ok(AdvanceOutcome::Moved { now: current });
    }
    let forward =
        seen.is_none_or(|s| s == req.to || store.git.is_ancestor(s, req.to).unwrap_or(false));
    if on_main_line && forward {
        finish_seen(store, seen, req.to, req.sync_seen);
    }
    Ok(AdvanceOutcome::AlreadyThere)
}

fn head_matches(wd: &WorkDir, branch: &str, commit: &str) -> Result<bool> {
    let (h, b) = wd.git.head_position(&wd.gitdir)?;
    Ok(h == commit && b.as_deref() == Some(branch))
}

fn advance_ref_only(
    store: &Store,
    req: &Advance<'_>,
    seen: Option<&str>,
    on_main_line: bool,
) -> Result<AdvanceOutcome> {
    if req.who == Who::Follow {
        test_pause("follow");
        if let Some(what) =
            worktree::branch_in_use(store, req.branch, &store.main_branch, Some(req.from))
        {
            let why = format!("有目录正在这个分支上做 git {what}，做完之前不动它");
            set_note(
                store,
                (req.to, req.from),
                Note {
                    kind: "blocked",
                    reason: None,
                    paths: &[],
                    why: &why,
                    dir: None,
                    dirty: false,
                    failed: true,
                },
            )?;
            return Ok(AdvanceOutcome::Blocked { why, dirty: false });
        }
    }
    match store
        .git
        .update_ref(req.branch, req.to, Some(req.from), Some(req.message))?
    {
        RefUpdate::Moved => {
            if on_main_line {
                finish_seen(store, seen, req.to, req.sync_seen);
            }
            Ok(AdvanceOutcome::Advanced)
        }
        RefUpdate::AlreadyThere => {
            if on_main_line {
                finish_seen(store, seen, req.to, req.sync_seen);
            }
            Ok(AdvanceOutcome::AlreadyThere)
        }
        RefUpdate::Raced { now } => Ok(AdvanceOutcome::Moved { now }),
        RefUpdate::LockBusy { detail } => Ok(AdvanceOutcome::Busy { detail }),
    }
}

fn check_worktree_ready(
    store: &Store,
    req: &Advance<'_>,
    wd: &WorkDir,
) -> Result<Option<AdvanceOutcome>> {
    if !matches!(
        worktree::locate_at(&wd.git, &wd.root, &wd.gitdir),
        Location::Live { .. }
    ) {
        return Ok(Some(AdvanceOutcome::Busy {
            detail: format!("工作目录 {} 暂时不可用", wd.root.display()),
        }));
    }
    if req.who == Who::Follow
        && let Some(why) = wd.midway(false)
    {
        let note_why = format!("检出它的目录 {} 里{why}", wd.root.display());
        set_note(
            store,
            (req.to, req.from),
            Note {
                kind: "blocked",
                reason: None,
                paths: &[],
                why: &note_why,
                dir: Some(&wd.root),
                dirty: false,
                failed: true,
            },
        )?;
        return Ok(Some(AdvanceOutcome::Blocked {
            why: note_why,
            dirty: false,
        }));
    }
    if req.who == Who::Follow {
        test_pause("follow");
        test_pause("follow_checked_out");
    }
    if !head_matches(wd, req.branch, req.from)? {
        return Ok(Some(AdvanceOutcome::Moved {
            now: store.git.ref_commit(req.branch)?,
        }));
    }
    Ok(None)
}

fn apply_worktree_tree(
    store: &Store,
    req: &Advance<'_>,
    wd: &WorkDir,
    from_tree: &str,
    to_tree: &str,
    use_journal: bool,
    record_dirty_note: bool,
) -> Result<Option<AdvanceOutcome>> {
    if req.who == Who::Follow {
        test_pause("follow_merge");
    }
    let real_index = wd.gitdir.join("index").to_string_lossy().into_owned();
    let ignored = wd.ignored_in_the_way(from_tree, to_tree, &real_index)?;
    if !ignored.is_empty() {
        let named: Vec<&str> = ignored.iter().take(20).map(String::as_str).collect();
        let why = format!(
            "检出它的目录 {} 里有被 git 忽略的文件挡着新文件：{}。把它们挪走或者删掉后运行 aigit sync",
            wd.root.display(),
            named.join("、")
        );
        if req.who == Who::Follow {
            set_note(
                store,
                (req.to, req.from),
                Note {
                    kind: "blocked",
                    reason: None,
                    paths: &ignored,
                    why: &why,
                    dir: Some(&wd.root),
                    dirty: false,
                    failed: true,
                },
            )?;
        }
        return Ok(Some(AdvanceOutcome::Blocked { why, dirty: false }));
    }
    let out = wd
        .git
        .exec(&["read-tree", "-m", "-u", from_tree, to_tree], &[], None)?;
    if out.code != 0 {
        if wd.gitdir.join("index.lock").exists() {
            return Ok(Some(AdvanceOutcome::Busy {
                detail: out.stderr.trim().to_string(),
            }));
        }
        // Re-check branch & HEAD so a concurrent switch/commit/reset during `read-tree`
        // is never mistaken for a local-edit block (no spurious `branch_apart`).
        if store.git.ref_commit(req.branch)?.as_deref() != Some(req.from)
            || !head_matches(wd, req.branch, req.from)?
        {
            return Ok(Some(AdvanceOutcome::Moved {
                now: store.git.ref_commit(req.branch)?,
            }));
        }
        let detail = out.stderr.trim();
        let why = format!(
            "git 没有让检出它的目录 {} 前进（多半是那里有没提交的改动挡着）。在那里运行 aigit sync 可以把主干并进去。git 的原话：{detail}",
            wd.root.display()
        );
        if req.who == Who::Follow && record_dirty_note {
            set_note(
                store,
                (req.to, req.from),
                Note {
                    kind: "blocked",
                    reason: None,
                    paths: &[],
                    why: &why,
                    dir: Some(&wd.root),
                    dirty: true,
                    failed: false,
                },
            )?;
        }
        return Ok(Some(AdvanceOutcome::Blocked { why, dirty: true }));
    }
    if use_journal {
        let pending = PendingMove {
            branch: req.branch.to_string(),
            from: req.from.to_string(),
            to: req.to.to_string(),
        };
        if let Err(e) = journal::save(store, &pending) {
            let _ = wd
                .git
                .exec(&["read-tree", "-m", "-u", to_tree, from_tree], &[], None);
            return Err(e);
        }
    }
    Ok(None)
}

fn advance_worktree(
    store: &Store,
    req: &Advance<'_>,
    wd: &WorkDir,
    use_journal: bool,
    record_dirty_note: bool,
    seen: Option<&str>,
    on_main_line: bool,
) -> Result<AdvanceOutcome> {
    if let Some(early) = check_worktree_ready(store, req, wd)? {
        return Ok(early);
    }
    let from_tree = store.git.tree_of(req.from)?;
    let to_tree = store.git.tree_of(req.to)?;
    let updated_tree = from_tree != to_tree;
    if updated_tree {
        if let Some(early) = apply_worktree_tree(
            store,
            req,
            wd,
            &from_tree,
            &to_tree,
            use_journal,
            record_dirty_note,
        )? {
            return Ok(early);
        }
    } else if req.who == Who::Follow {
        test_pause("follow_merge");
    }
    if use_journal {
        test_pause("main_hook_move");
        failpoint("main_hook_before_ref");
    }
    let rollback = || {
        wd.git
            .exec(&["read-tree", "-m", "-u", &to_tree, &from_tree], &[], None)
    };
    // Check 2: verify `<gitdir>/HEAD` still points to `branch` at `from` before moving the ref.
    if !head_matches(wd, req.branch, req.from)? {
        if updated_tree {
            if use_journal {
                journal::clear(store);
            }
            let _ = rollback();
        }
        return Ok(AdvanceOutcome::Moved {
            now: store.git.ref_commit(req.branch)?,
        });
    }
    let res = store
        .git
        .update_ref(req.branch, req.to, Some(req.from), Some(req.message))?;
    match res {
        RefUpdate::Moved | RefUpdate::AlreadyThere => {
            if use_journal && updated_tree {
                journal::clear(store);
            }
            if on_main_line {
                finish_seen(store, seen, req.to, req.sync_seen);
            }
            Ok(if res == RefUpdate::Moved {
                AdvanceOutcome::Advanced
            } else {
                AdvanceOutcome::AlreadyThere
            })
        }
        RefUpdate::Raced { now } => {
            if updated_tree {
                if use_journal {
                    journal::clear(store);
                }
                let back = rollback()?;
                if back.code != 0 && use_journal {
                    return err("git", format!("撤回工作区更新失败：{}", back.stderr.trim()));
                }
            }
            Ok(AdvanceOutcome::Moved { now })
        }
        RefUpdate::LockBusy { detail } => {
            // For `post-commit` journal, keep both the updated tree and journal so `recover`
            // finishes the ref move once the transient lock clears.
            if updated_tree && !use_journal {
                let _ = rollback();
            }
            Ok(AdvanceOutcome::Busy { detail })
        }
    }
}

fn advance_index_only(
    store: &Store,
    req: &Advance<'_>,
    wd: &WorkDir,
    seen: Option<&str>,
    on_main_line: bool,
) -> Result<AdvanceOutcome> {
    if !matches!(
        worktree::locate_at(&wd.git, &wd.root, &wd.gitdir),
        Location::Live { .. }
    ) {
        return Ok(AdvanceOutcome::Busy {
            detail: format!("工作目录 {} 暂时不可用", wd.root.display()),
        });
    }
    if !head_matches(wd, req.branch, req.from)? {
        return Ok(AdvanceOutcome::Moved {
            now: store.git.ref_commit(req.branch)?,
        });
    }
    let from_tree = store.git.tree_of(req.from)?;
    let to_tree = store.git.tree_of(req.to)?;
    let changed_index = from_tree != to_tree;
    if changed_index && wd.reset_index(&to_tree)? == IndexReset::LockBusy {
        return Ok(AdvanceOutcome::Busy {
            detail: "index.lock 被占用".to_string(),
        });
    }
    failpoint("merge_index");
    test_pause("finalize_move_head");
    if !head_matches(wd, req.branch, req.from)? {
        if changed_index
            && let Ok((cur_head, _)) = wd.git.head_position(&wd.gitdir)
            && store.git.tree_of(&cur_head).ok().as_deref() == Some(from_tree.as_str())
        {
            let _ = wd.reset_index(&from_tree);
        }
        return Ok(AdvanceOutcome::Moved {
            now: store.git.ref_commit(req.branch)?,
        });
    }
    let res = store
        .git
        .update_ref(req.branch, req.to, Some(req.from), Some(req.message))?;
    match res {
        RefUpdate::Moved | RefUpdate::AlreadyThere => {
            if on_main_line {
                finish_seen(store, seen, req.to, req.sync_seen);
            }
            Ok(if res == RefUpdate::Moved {
                AdvanceOutcome::Advanced
            } else {
                AdvanceOutcome::AlreadyThere
            })
        }
        RefUpdate::Raced { now } => {
            restore_index_if_at(wd, req.from, &from_tree, changed_index);
            Ok(AdvanceOutcome::Moved { now })
        }
        RefUpdate::LockBusy { detail } => {
            restore_index_if_at(wd, req.from, &from_tree, changed_index);
            Ok(AdvanceOutcome::Busy { detail })
        }
    }
}

fn restore_index_if_at(wd: &WorkDir, commit: &str, tree: &str, changed: bool) {
    if changed
        && wd
            .git
            .head_position(&wd.gitdir)
            .ok()
            .is_some_and(|(h, _)| h == commit)
    {
        let _ = wd.reset_index(tree);
    }
}

fn record_blocked_locked(
    store: &Store,
    req: &Advance<'_>,
    wd: &WorkDir,
    why: &str,
    dirty: bool,
    failed: bool,
    main_now: Option<&str>,
) -> Result<AdvanceOutcome> {
    if main_now != Some(req.to) || !head_matches(wd, req.branch, req.from)? {
        return Ok(AdvanceOutcome::Moved {
            now: store.git.ref_commit(req.branch)?,
        });
    }
    set_note(
        store,
        (req.to, req.from),
        Note {
            kind: "blocked",
            reason: None,
            paths: &[],
            why,
            dir: Some(&wd.root),
            dirty,
            failed,
        },
    )?;
    Ok(AdvanceOutcome::Blocked {
        why: why.to_string(),
        dirty,
    })
}
