//! Taking git commits from `refs/heads/<main>` into `refs/aigit/main`
//! via the kernel `op: "advance"` request (W25).
//! Main only moves forward: a reset or rewrite on `refs/heads/<main>` never
//! moves `refs/aigit/main` back, and prints a notice to stderr.
//!
//! Crash ordering for the rewrite notice and `branch_note` / `branch_seen`:
//! always emit the stderr warning BEFORE persisting `branch_note` or updating
//! `branch_seen` in `cli/state.db`. Dying in between leaves the CLI mark
//! unchanged so the next command repeats the warning ("多说一遍") instead of
//! suppressing it forever ("再也不说").
use super::branch::branch_lock;
use super::state::{
    NOTE, Note, branch_at, forget_note, note_matches_branch, raw_note_for, remember, seen_and_note,
    seen_key, set_note,
};
use crate::center::Center;
use crate::mainhook::journal;
use aigit_core::error::Result;
use aigit_core::git::MAIN;
use aigit_core::platform::{failpoint, test_pause};
use serde_json::json;

/// Outcome of intake: `Some((main, branch))` when `aigit.main` is behind `refs/aigit/main`.
pub(super) struct Looked {
    pub behind: Option<(String, String)>,
}

enum IntakeStep {
    Done(Looked),
    CheckMainViaAttached {
        branch: String,
        raw_note: Option<String>,
    },
    Advance {
        main: String,
        branch: String,
        seen: Option<String>,
    },
}

/// Returns `Some(old)` when `seen` exists and `branch` is no longer a descendant
/// of `old` (the branch was reset or rewritten since last alignment).
pub(super) fn moved_back(center: &Center, seen: Option<&str>, branch: &str) -> Option<String> {
    let old = seen?;
    if old == branch {
        return None;
    }
    (!center.git.is_ancestor(old, branch).unwrap_or(false)).then(|| old.to_string())
}

fn warn_branch_rewritten(center: &Center, old: &str, new: &str) {
    let old_s = &old[..old.len().min(12)];
    let new_s = &new[..new.len().min(12)];
    eprintln!(
        "aigit: {} 分支被退回或改写过（{old_s} → {new_s}）。主干只往前加，不跟着退；要撤回落地用 aigit revert <落地提交>，要回到某个提交用 aigit revert --to <提交>。",
        center.main_branch
    );
}

/// Inspect `refs/aigit/main` vs `refs/heads/<main>` inside `branch.lock`.
/// Forward/merge intake is returned as `IntakeStep::Advance` so `op: "advance"`
/// runs OUTSIDE `branch.lock` (W25).
/// When `defer_rewrite` is true (background `queue run` / `plugin run`), a branch
/// moved back or rewritten relative to `branch_seen` is left untouched for the next
/// foreground command so the stderr notice reaches a user instead of a log.
fn inspect_intake_locked(
    center: &Center,
    defer_rewrite: bool,
    fetch_attached: bool,
) -> Result<IntakeStep> {
    let git = &center.git;
    let (seen, raw_note) = seen_and_note(center)?;
    test_pause("look");
    let Some(branch) = branch_at(center)? else {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    };
    if fetch_attached && seen.as_deref() == Some(branch.as_str()) {
        return Ok(IntakeStep::CheckMainViaAttached { branch, raw_note });
    }
    let Some(main) = git.ref_commit(MAIN)? else {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    };
    if main == branch {
        remember(center, seen.as_deref(), &branch)?;
        if raw_note.as_deref().is_some_and(|s| !s.is_empty()) {
            center.cli.delete(NOTE)?;
        }
        return Ok(IntakeStep::Done(Looked { behind: None }));
    }
    if seen.as_deref() == Some(branch.as_str()) {
        return Ok(IntakeStep::Done(Looked {
            behind: Some((main, branch)),
        }));
    }
    if defer_rewrite && moved_back(center, seen.as_deref(), &branch).is_some() {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    }
    if git.is_ancestor(&branch, &main)? {
        let back = moved_back(center, seen.as_deref(), &branch);
        // Warn before writing `branch_seen`: crashing in between repeats the
        // warning on the next run instead of losing it forever.
        if let Some(old) = back {
            warn_branch_rewritten(center, &old, &branch);
            failpoint("branch_seen_before_write");
        }
        remember(center, seen.as_deref(), &branch)?;
        return Ok(IntakeStep::Done(Looked {
            behind: Some((main, branch)),
        }));
    }
    if raw_note_for(center, raw_note.as_deref(), &main, &branch) {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    }
    Ok(IntakeStep::Advance { main, branch, seen })
}

#[allow(clippy::too_many_arguments)]
fn note_advance_failure(
    center: &Center,
    main: &str,
    branch: &str,
    seen: Option<&str>,
    kind: &str,
    reason: Option<&str>,
    paths: &[String],
    why: &str,
) -> Result<Looked> {
    if let Some(_turn) = branch_lock(center, false)? {
        let already_told = note_matches_branch(center, branch);
        // Warn before persisting `branch_note`: if the process dies in between,
        // `branch_note` stays unwritten so the next run warns again ("多说一遍").
        if !already_told && let Some(old) = moved_back(center, seen, branch) {
            warn_branch_rewritten(center, &old, branch);
            failpoint("branch_note_before_write");
        }
        set_note(
            center,
            (main, branch),
            Note {
                kind,
                reason,
                paths,
                why,
                dir: None,
                dirty: false,
                failed: true,
            },
        )?;
    }
    Ok(Looked { behind: None })
}

/// Forward/merge intake via `op: "advance"` outside `branch.lock`.
fn run_core_advance(
    center: &Center,
    main: &str,
    branch: &str,
    seen: Option<&str>,
    readonly: bool,
    wd: Option<&mut crate::workdir::WorkDir>,
) -> Result<Looked> {
    let msg = format!("aigit: 并入分支 {} 上的提交", center.main_branch);
    let req = json!({
        "op": "advance",
        "commit": branch,
        "merge": true,
        "message": msg,
    });
    match center.ask(req) {
        Ok(ans) => {
            let new_main = ans["main"].as_str().unwrap_or(main).to_string();
            let mut still_on_branch = true;
            if let Some(_turn) = branch_lock(center, false)? {
                let cur_branch = branch_at(center)?;
                still_on_branch = cur_branch.as_deref() == Some(branch)
                    || cur_branch
                        .as_deref()
                        .is_some_and(|cur| center.git.is_ancestor(branch, cur).unwrap_or(false));
                if still_on_branch {
                    let (cur_seen, _) = seen_and_note(center)?;
                    let already_told = note_matches_branch(center, branch);
                    // Only warn if `branch_seen` still matches `seen` (another
                    // process has not already handled this rewrite). Warn before
                    // persisting `branch_seen` so a crash in between repeats it.
                    if cur_seen.as_deref() == seen
                        && !already_told
                        && let Some(old) = moved_back(center, seen, branch)
                    {
                        warn_branch_rewritten(center, &old, branch);
                        failpoint("branch_seen_before_write");
                    }
                    let _ = remember(center, seen, branch);
                    let _ = forget_note(center);
                }
            }
            let behind = (still_on_branch && new_main != branch)
                .then(|| (new_main.clone(), branch.to_string()));
            if still_on_branch && new_main == branch {
                close_main_checkout_at_trunk(center, wd, &new_main, readonly);
            }
            crate::workdir::close_gone(center);
            Ok(Looked { behind })
        }
        Err(e) if e.code == "conflict" => {
            let paths = crate::workdir::strings(&e.data["paths"]);
            note_advance_failure(center, main, branch, seen, "conflict", None, &paths, "")
        }
        Err(e) if e.code == "unrelated" => {
            note_advance_failure(center, main, branch, seen, "unrelated", None, &[], "")
        }
        Err(e) if e.code == "landing_outside" => {
            let commits = crate::workdir::items(&e.data["commits"])
                .map(crate::text::short)
                .collect::<Vec<_>>()
                .join("、");
            let why = format!(
                "提交 {commits} 带有落地或撤回说明，分支对齐已暂停。若来自共有主干，请保留原提交，由同步程序带入；本机手写的说明行请核对来源。"
            );
            note_advance_failure(
                center,
                main,
                branch,
                seen,
                "apart",
                Some("landing_outside"),
                &[],
                &why,
            )
        }
        Err(e) => Err(e),
    }
}

/// Close a clean main checkout's attached change once `intake` has moved
/// `refs/aigit/main` to match its `HEAD` (W13).
fn close_main_checkout_at_trunk(
    center: &Center,
    wd: Option<&mut crate::workdir::WorkDir>,
    new_main: &str,
    readonly: bool,
) {
    if let Some(wd) = wd {
        let _ = crate::workdir::close_if_done_at_main(center, wd, new_main);
        return;
    }
    let Ok(crate::workdir::worktree::CheckedOut::Live(wt)) =
        crate::workdir::worktree::checked_out(center, &super::state::branch_ref(center))
    else {
        return;
    };
    if readonly
        && (wt.gitdir.join(crate::workdir::write::WORK_JOURNAL).exists()
            || crate::workdir::WorkDir::blocks_readonly_align(&wt.gitdir))
    {
        return;
    }
    if let Ok(crate::workdir::TryOpen::Free(mut main_wd)) =
        crate::workdir::WorkDir::try_open_at(center, wt.root, wt.gitdir)
    {
        let _ = crate::workdir::close_if_done_at_main(center, &mut main_wd, new_main);
        let _ = main_wd.save_if_dirty();
    }
}

/// Run intake once (non-blocking when `!wait`). When `fetch_attached` is true
/// and `branch_seen == branch` (the hot path), coalesces reading `refs/aigit/main`
/// with `close_gone`'s `op: "changes"` (`attached: true`) outside `branch.lock`.
/// Returns `None` if `branch.lock` was busy.
pub(super) fn take_in(
    center: &Center,
    wait: bool,
    defer_rewrite: bool,
    fetch_attached: bool,
    readonly: bool,
    mut wd: Option<&mut crate::workdir::WorkDir>,
) -> Result<Option<Looked>> {
    if readonly
        && center
            .dir
            .join(crate::workdir::write::MAIN_JOURNAL)
            .exists()
    {
        return Ok(Some(Looked { behind: None }));
    }
    let step = {
        let Some(_turn) = branch_lock(center, wait)? else {
            return Ok(None);
        };
        if let Err(e) = journal::recover(center, wd.as_deref_mut()) {
            eprintln!("aigit: 主检出更新未完成，下次重试：{}", e.message);
            return Ok(None);
        }
        inspect_intake_locked(center, defer_rewrite, fetch_attached)?
    };
    let looked = match step {
        IntakeStep::Done(looked) => looked,
        IntakeStep::CheckMainViaAttached { branch, raw_note } => {
            let (main, _) = center.fetch_attached()?;
            if main == branch {
                if raw_note.as_deref().is_some_and(|s| !s.is_empty())
                    && let Some(_turn) = branch_lock(center, false)?
                    && branch_at(center)?.as_deref() == Some(main.as_str())
                {
                    center.cli.delete(NOTE)?;
                }
                Looked { behind: None }
            } else {
                Looked {
                    behind: Some((main, branch)),
                }
            }
        }
        IntakeStep::Advance { main, branch, seen } => {
            run_core_advance(center, &main, &branch, seen.as_deref(), readonly, wd)?
        }
    };
    Ok(Some(looked))
}

/// When a user-initiated command (`sync`/`abandon`) runs directly on the
/// `aigit.main` checkout, ensure any external move on `refs/heads/<main>`
/// was ingested even if `branch.lock` was busy during `center()`'s
/// non-blocking `align` (W01 #6).
///
/// Global lock order preserved: caller holds `aigit-work.lock`; we acquire
/// `branch.lock(B)` only when `branch != main && seen != branch`.
pub(crate) fn ensure_intake_synced(
    center: &Center,
    wd: &mut crate::workdir::WorkDir,
) -> Result<()> {
    let has_journal = center
        .dir
        .join(crate::workdir::write::MAIN_JOURNAL)
        .exists();
    if !has_journal {
        let Some(main) = center.git.ref_commit(MAIN)? else {
            return Ok(());
        };
        let Some(branch) = branch_at(center)? else {
            return Ok(());
        };
        if branch == main {
            return Ok(());
        }
        let seen = center.cli.get(&seen_key(center))?;
        if seen.as_deref() == Some(branch.as_str()) {
            return Ok(());
        }
    }
    let _ = take_in(center, true, false, false, false, Some(wd))?;
    Ok(())
}
