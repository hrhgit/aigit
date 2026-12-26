//! Single entry point (`advance`) for every move of the mirrored `aigit.main` branch.
use super::state::{Note, finish_seen, set_note};
use crate::center::Center;
use crate::workdir::WorkDir;
use crate::workdir::worktree::{self, Location};
use crate::workdir::write::{IndexMove, MAIN_JOURNAL, WriteStep, raced_past, staged_why};
use aigit_core::RefUpdate;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{LockGuard, failpoint, test_pause};
use std::path::Path;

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
        wd: &'a mut WorkDir,
        record_dirty_note: bool,
    },
    /// Files were already updated; reconcile the index
    /// and branch ref inside `branch.lock` via `WorkDir::advance_index_and_ref`.
    IndexOnly {
        wd: &'a WorkDir,
        mode: IndexMove,
        journal: Option<&'a Path>,
    },
    /// Record a `Blocked` note inside `branch.lock` only if branch, `branch_seen`,
    /// `refs/aigit/main`, and `<gitdir>/HEAD` are all still at the expected commit.
    RecordBlocked {
        wd: &'a WorkDir,
        why: &'a str,
        paths: &'a [String],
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
pub(crate) fn branch_lock(center: &Center, wait: bool) -> Result<Option<LockGuard>> {
    let path = center.lock_path(LOCK);
    if wait {
        Ok(Some(LockGuard::take(&path)?))
    } else {
        LockGuard::try_take(&path)
    }
}

/// Single entry point for moving `refs/heads/<main>` (with optional checkout
/// update) inside `branch.lock`.
pub(crate) fn advance(center: &Center, mut req: Advance<'_>) -> Result<AdvanceOutcome> {
    let _turn = if req.lock_held {
        None
    } else {
        match branch_lock(center, req.who == Who::User)? {
            Some(lock) => Some(lock),
            None => {
                return Ok(AdvanceOutcome::Busy {
                    detail: "branch.lock 被别的命令占用".to_string(),
                });
            }
        }
    };

    let current = center.git.ref_commit(req.branch)?;
    let seen = center.cli.get(&seen_key(center))?;
    let main_now = center.git.ref_commit(MAIN)?;
    let on_main_line = main_now
        .as_deref()
        .is_some_and(|m| m == req.to || center.git.is_ancestor(req.to, m).unwrap_or(false));

    if req.from == req.to && !matches!(req.checkout, Some(Checkout::IndexOnly { .. })) {
        return finish_same_commit(center, &req, current, seen.as_deref(), on_main_line);
    }
    if current.as_deref() == Some(req.to) && req.checkout.is_none() {
        if on_main_line {
            finish_seen(center, seen.as_deref(), req.to, req.sync_seen);
        }
        return Ok(AdvanceOutcome::AlreadyThere);
    }
    if current.as_deref() != Some(req.from) {
        return Ok(AdvanceOutcome::Moved { now: current });
    }
    if req.who == Who::Follow
        && (seen.as_deref() != Some(req.from)
            || !on_main_line
            || !center.git.is_ancestor(req.from, req.to)?)
    {
        return Ok(AdvanceOutcome::Moved { now: current });
    }

    match req.checkout.take() {
        None => advance_ref_only(
            center,
            &req,
            seen.as_deref(),
            on_main_line,
            main_now.as_deref(),
        ),
        Some(Checkout::Worktree {
            wd,
            record_dirty_note,
        }) => advance_worktree(
            center,
            &req,
            wd,
            record_dirty_note,
            seen.as_deref(),
            on_main_line,
            main_now.as_deref(),
        ),
        Some(Checkout::IndexOnly { wd, mode, journal }) => advance_index_only(
            center,
            &req,
            wd,
            mode,
            journal,
            seen.as_deref(),
            on_main_line,
        ),
        Some(Checkout::RecordBlocked {
            wd,
            why,
            paths,
            dirty,
            failed,
        }) => record_blocked_locked(
            center,
            &req,
            wd,
            why,
            paths,
            dirty,
            failed,
            main_now.as_deref(),
        ),
    }
}

fn finish_same_commit(
    center: &Center,
    req: &Advance<'_>,
    current: Option<String>,
    seen: Option<&str>,
    on_main_line: bool,
) -> Result<AdvanceOutcome> {
    if current.as_deref() != Some(req.to) {
        return Ok(AdvanceOutcome::Moved { now: current });
    }
    let forward =
        seen.is_none_or(|s| s == req.to || center.git.is_ancestor(s, req.to).unwrap_or(false));
    if on_main_line && forward {
        finish_seen(center, seen, req.to, req.sync_seen);
    }
    Ok(AdvanceOutcome::AlreadyThere)
}

fn head_matches(wd: &WorkDir, branch: &str, commit: &str) -> Result<bool> {
    let (h, b) = wd.git.head_position(&wd.gitdir)?;
    Ok(h == commit && b.as_deref() == Some(branch))
}

fn finish_update(
    center: &Center,
    req: &Advance<'_>,
    res: RefUpdate,
    seen: Option<&str>,
    on_main_line: bool,
) -> AdvanceOutcome {
    if on_main_line {
        finish_seen(center, seen, req.to, req.sync_seen);
    }
    if res == RefUpdate::Moved {
        AdvanceOutcome::Advanced
    } else {
        AdvanceOutcome::AlreadyThere
    }
}

fn check_live(wd: &WorkDir) -> Option<AdvanceOutcome> {
    if matches!(
        worktree::locate_at(&wd.git, &wd.root, &wd.gitdir),
        Location::Live { .. }
    ) {
        return None;
    }
    Some(AdvanceOutcome::Busy {
        detail: format!("工作目录 {} 暂时不可用", wd.root.display()),
    })
}

fn moved_now(center: &Center, req: &Advance<'_>) -> Result<AdvanceOutcome> {
    Ok(AdvanceOutcome::Moved {
        now: center.git.ref_commit(req.branch)?,
    })
}

fn advance_ref_only(
    center: &Center,
    req: &Advance<'_>,
    seen: Option<&str>,
    on_main_line: bool,
    main_now: Option<&str>,
) -> Result<AdvanceOutcome> {
    if req.who == Who::Follow {
        test_pause("follow");
        test_pause("follow_ref_only");
        if let Some(what) =
            worktree::branch_in_use(center, req.branch, &center.main_branch, Some(req.from))
        {
            let why = format!("有目录正在这个分支上做 git {what}，做完之前不动它");
            set_note(
                center,
                (main_now.unwrap_or(req.to), req.from),
                Note::blocked(&why, &[], None, false, true),
            )?;
            return Ok(AdvanceOutcome::Blocked { why, dirty: false });
        }
        // A checkout or rebase abort may have reattached HEAD since the
        // caller selected the ref-only path. Let follow rediscover it.
        if !matches!(
            worktree::checked_out(center, req.branch)?,
            worktree::CheckedOut::Nowhere
        ) {
            return Ok(AdvanceOutcome::Busy {
                detail: "分支已有检出，需要重新检查工作目录".to_string(),
            });
        }
    }
    let res = center
        .git
        .update_ref(req.branch, req.to, Some(req.from), Some(req.message))?;
    match res {
        RefUpdate::Moved | RefUpdate::AlreadyThere => {
            Ok(finish_update(center, req, res, seen, on_main_line))
        }
        RefUpdate::Raced { now } => Ok(AdvanceOutcome::Moved { now }),
        RefUpdate::LockBusy { detail } => Ok(AdvanceOutcome::Busy { detail }),
    }
}

fn check_worktree_ready(
    center: &Center,
    req: &Advance<'_>,
    wd: &WorkDir,
    main_now: Option<&str>,
) -> Result<Option<AdvanceOutcome>> {
    if let Some(busy) = check_live(wd) {
        return Ok(Some(busy));
    }
    if req.who == Who::Follow
        && let Some(why) = wd.midway(false)
    {
        let note_why = format!("检出它的目录 {} 里{why}", wd.root.display());
        set_note(
            center,
            (main_now.unwrap_or(req.to), req.from),
            Note::blocked(&note_why, &[], Some(&wd.root), false, true),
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
        return Ok(Some(moved_now(center, req)?));
    }
    Ok(None)
}

fn check_ignored_in_way(
    center: &Center,
    req: &Advance<'_>,
    wd: &WorkDir,
    from_tree: &str,
    to_tree: &str,
    main_now: Option<&str>,
) -> Result<Option<AdvanceOutcome>> {
    let Some(ignored) = wd.ignored_in_the_way(from_tree, to_tree)? else {
        return Ok(None);
    };
    let why = format!(
        "检出它的目录 {} 里有被 git 忽略的文件挡着新文件：{}。把它们挪走或者删掉后运行 aigit sync",
        wd.root.display(),
        ignored.summary()
    );
    if req.who == Who::Follow {
        set_note(
            center,
            (main_now.unwrap_or(req.to), req.from),
            Note::blocked(&why, &ignored.paths, Some(&wd.root), false, true),
        )?;
    }
    Ok(Some(AdvanceOutcome::Blocked { why, dirty: false }))
}

fn worktree_step(
    center: &Center,
    wd: &WorkDir,
    req: &Advance<'_>,
    from_tree: &str,
    to_tree: &str,
) -> WriteStep {
    let files = crate::workdir::TreeMove {
        from: from_tree.into(),
        to: to_tree.into(),
    };
    let make = if req.who == Who::Follow {
        WriteStep::follow
    } else {
        WriteStep::replay
    };
    make(
        wd.git_dir_rel(center),
        req.branch.into(),
        req.from.into(),
        req.to.into(),
        files,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_worktree_tree(
    center: &Center,
    req: &Advance<'_>,
    wd: &WorkDir,
    pending: &mut WriteStep,
    journal_path: &Path,
    record_dirty_note: bool,
    main_now: Option<&str>,
) -> Result<Option<AdvanceOutcome>> {
    let files = pending.files().clone();
    let from_tree = files.from.as_str();
    let to_tree = files.to.as_str();
    let plan = wd.staged_write_plan(center, from_tree, to_tree, IndexMove::Follow)?;
    if req.who == Who::Follow {
        test_pause("follow_merge");
    }
    if let Some(early) = check_ignored_in_way(center, req, wd, from_tree, to_tree, main_now)? {
        return Ok(Some(early));
    }
    let write = match plan {
        Ok(write) => write,
        Err(paths) => {
            let why = staged_why(&paths);
            if req.who == Who::Follow && record_dirty_note {
                set_note(
                    center,
                    (main_now.unwrap_or(req.to), req.from),
                    Note::blocked(&why, &paths, Some(&wd.root), true, false),
                )?;
            }
            return Ok(Some(AdvanceOutcome::Blocked { why, dirty: true }));
        }
    };
    pending.save(journal_path)?;
    failpoint("main_checkout_before_files");
    let result = write.checkout(wd, journal_path, pending, || {
        head_matches(wd, req.branch, req.from)
    });
    match result {
        Ok(()) => {
            failpoint("main_checkout_after_index");
        }
        Err(e) if e.code == "moved" => {
            WriteStep::clear(journal_path)?;
            return Ok(Some(moved_now(center, req)?));
        }
        Err(e) if e.code == "busy" => {
            return Ok(Some(AdvanceOutcome::Busy { detail: e.message }));
        }
        Err(e) if e.code == "changed" => {
            WriteStep::clear(journal_path)?;
            if !head_matches(wd, req.branch, req.from)? {
                return Ok(Some(moved_now(center, req)?));
            }
            let stderr = e.message;
            let why = format!(
                "git 没有让检出它的目录 {} 前进（多半是那里有没提交的改动挡着）。在那里运行 aigit sync 可以把主干并进去。git 的原话：{stderr}",
                wd.root.display()
            );
            if req.who == Who::Follow && record_dirty_note {
                let note_main = main_now.unwrap_or(req.to);
                let paths =
                    crate::workdir::unpublished::dirty_overlap_paths(wd, from_tree, to_tree);
                set_note(
                    center,
                    (note_main, req.from),
                    Note::blocked(&why, &paths, Some(&wd.root), true, false),
                )?;
            }
            return Ok(Some(AdvanceOutcome::Blocked { why, dirty: true }));
        }
        Err(e) => return Err(e),
    }
    Ok(None)
}

fn rollback_pending(
    center: &Center,
    wd: &mut WorkDir,
    pending: &WriteStep,
    journal_path: &Path,
) -> Result<Option<AdvanceOutcome>> {
    match pending.rollback_and_clear(center, wd, journal_path) {
        Ok(()) => Ok(None),
        Err(e) if e.code == "busy" => Ok(Some(AdvanceOutcome::Busy { detail: e.message })),
        Err(e) => Err(e),
    }
}

fn advance_worktree(
    center: &Center,
    req: &Advance<'_>,
    wd: &mut WorkDir,
    record_dirty_note: bool,
    seen: Option<&str>,
    on_main_line: bool,
    main_now: Option<&str>,
) -> Result<AdvanceOutcome> {
    if let Some(early) = check_worktree_ready(center, req, wd, main_now)? {
        return Ok(early);
    }
    let from_tree = center.git.tree_of(req.from)?;
    let to_tree = center.git.tree_of(req.to)?;
    let updated_tree = from_tree != to_tree;
    let journal_path = center.dir.join(MAIN_JOURNAL);
    let mut pending = worktree_step(center, wd, req, &from_tree, &to_tree);
    if updated_tree {
        if let Some(early) = apply_worktree_tree(
            center,
            req,
            wd,
            &mut pending,
            &journal_path,
            record_dirty_note,
            main_now,
        )? {
            return Ok(early);
        }
    } else {
        if req.who == Who::Follow {
            test_pause("follow_merge");
        }
        pending.save(&journal_path)?;
    }
    if req.who == Who::User {
        test_pause("main_hook_move");
        failpoint("main_hook_before_ref");
    }
    // Check 2: verify `<gitdir>/HEAD` still points to `branch` at `from` before moving the ref.
    if !head_matches(wd, req.branch, req.from)? {
        if let Some(busy) = rollback_pending(center, wd, &pending, &journal_path)? {
            return Ok(busy);
        }
        return moved_now(center, req);
    }
    let res = WriteStep::move_ref(
        &center.git,
        Some(&journal_path),
        req.branch,
        req.from,
        req.to,
        req.message,
    )?;
    wd.clear_position();
    let past = raced_past(&center.git, &res, req.to)?;
    match res {
        RefUpdate::Moved | RefUpdate::AlreadyThere => {
            let outcome = finish_update(center, req, res, seen, on_main_line);
            pending.finish_checkout(center, wd)?;
            Ok(outcome)
        }
        // Someone else already moved the branch past `to`: done, keep the writes.
        RefUpdate::Raced { .. } if past => {
            pending.finish_checkout(center, wd)?;
            Ok(AdvanceOutcome::AlreadyThere)
        }
        RefUpdate::Raced { now } => {
            if let Some(busy) = rollback_pending(center, wd, &pending, &journal_path)? {
                return Ok(busy);
            }
            Ok(AdvanceOutcome::Moved { now })
        }
        RefUpdate::LockBusy { detail } => Ok(AdvanceOutcome::Busy { detail }),
    }
}

fn advance_index_only(
    center: &Center,
    req: &Advance<'_>,
    wd: &WorkDir,
    mode: IndexMove,
    journal: Option<&Path>,
    seen: Option<&str>,
    on_main_line: bool,
) -> Result<AdvanceOutcome> {
    let outcome = wd.advance_index_and_ref(
        center,
        Some(req.branch),
        req.from,
        req.to,
        req.message,
        mode,
        journal,
    )?;
    if matches!(
        outcome,
        AdvanceOutcome::Advanced | AdvanceOutcome::AlreadyThere
    ) && on_main_line
        && (req.from != req.to
            || seen
                .is_none_or(|s| s == req.to || center.git.is_ancestor(s, req.to).unwrap_or(false)))
    {
        finish_seen(center, seen, req.to, req.sync_seen);
    }
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
fn record_blocked_locked(
    center: &Center,
    req: &Advance<'_>,
    wd: &WorkDir,
    why: &str,
    paths: &[String],
    dirty: bool,
    failed: bool,
    main_now: Option<&str>,
) -> Result<AdvanceOutcome> {
    if main_now != Some(req.to) || !head_matches(wd, req.branch, req.from)? {
        return moved_now(center, req);
    }
    set_note(
        center,
        (req.to, req.from),
        Note::blocked(why, paths, Some(&wd.root), dirty, failed),
    )?;
    Ok(AdvanceOutcome::Blocked {
        why: why.to_string(),
        dirty,
    })
}
