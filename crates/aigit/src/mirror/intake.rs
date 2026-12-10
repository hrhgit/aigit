//! Taking git commits from `refs/heads/<main>` into `refs/aigit/main`
//! via the single kernel primitive `aigit_core::advance` (W25).
//! Main only moves forward: a reset or rewrite on `refs/heads/<main>` never
//! moves `refs/aigit/main` back, and prints a one-time notice to stderr.
use super::branch::branch_lock;
use super::state::{
    Note, branch_at, forget_note, note_for, note_matches_branch, remember, seen_key, set_note,
};
use crate::mainhook::journal;
use aigit_core::advance as core_advance;
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, test_pause};

/// Outcome of intake: `Some((main, branch))` when `aigit.main` is behind `refs/aigit/main`.
pub(super) struct Looked {
    pub behind: Option<(String, String)>,
}

enum IntakeStep {
    Done(Looked),
    Advance {
        main: String,
        branch: String,
        seen: Option<String>,
    },
}

/// Returns `Some(old)` when `seen` exists and `branch` is no longer a descendant
/// of `old` (the branch was reset or rewritten since last alignment).
fn moved_back(store: &Store, seen: Option<&str>, branch: &str) -> Option<String> {
    let old = seen?;
    if old == branch {
        return None;
    }
    (!store.git.is_ancestor(old, branch).unwrap_or(false)).then(|| old.to_string())
}

fn warn_branch_rewritten(store: &Store, old: &str, new: &str) {
    let old_s = &old[..old.len().min(12)];
    let new_s = &new[..new.len().min(12)];
    eprintln!(
        "aigit: {} 分支被退回或改写过（{old_s} → {new_s}）。主干只往前加，不跟着退；要撤回落地用 aigit revert <落地提交>，要回到某个提交用 aigit revert --to <提交>。",
        store.main_branch
    );
}

/// Inspect `refs/aigit/main` vs `refs/heads/<main>` inside `branch.lock`.
/// Forward/merge intake is returned as `IntakeStep::Advance` so `aigit_core::advance`
/// and `reconcile` run OUTSIDE `branch.lock` (W25).
/// When `defer_rewrite` is true (background `queue run` / `plugin run`), a branch
/// moved back or rewritten relative to `branch_seen` is left untouched for the next
/// foreground command so the one-time stderr notice reaches a user instead of a log.
fn inspect_intake_locked(store: &Store, defer_rewrite: bool) -> Result<IntakeStep> {
    let git = &store.git;
    let seen = store.meta(&seen_key(store))?;
    test_pause("look");
    let Some(main) = git.ref_commit(MAIN)? else {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    };
    let Some(branch) = branch_at(store)? else {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    };
    if main == branch {
        remember(store, seen.as_deref(), &branch)?;
        forget_note(store)?;
        return Ok(IntakeStep::Done(Looked { behind: None }));
    }
    if seen.as_deref() == Some(branch.as_str()) {
        return Ok(IntakeStep::Done(Looked {
            behind: Some((main, branch)),
        }));
    }
    if defer_rewrite && moved_back(store, seen.as_deref(), &branch).is_some() {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    }
    if git.is_ancestor(&branch, &main)? {
        let back = moved_back(store, seen.as_deref(), &branch);
        if remember(store, seen.as_deref(), &branch)?
            && let Some(old) = back
        {
            warn_branch_rewritten(store, &old, &branch);
        }
        return Ok(IntakeStep::Done(Looked {
            behind: Some((main, branch)),
        }));
    }
    if note_for(store, &main, &branch).is_some() {
        return Ok(IntakeStep::Done(Looked { behind: None }));
    }
    Ok(IntakeStep::Advance { main, branch, seen })
}

#[allow(clippy::too_many_arguments)]
fn note_advance_failure(
    store: &Store,
    main: &str,
    branch: &str,
    seen: Option<&str>,
    kind: &str,
    reason: Option<&str>,
    paths: &[String],
    why: &str,
) -> Result<Looked> {
    if let Some(_turn) = branch_lock(store, false)? {
        let already_told = note_matches_branch(store, branch);
        set_note(
            store,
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
        if !already_told && let Some(old) = moved_back(store, seen, branch) {
            warn_branch_rewritten(store, &old, branch);
        }
    }
    Ok(Looked { behind: None })
}

/// Forward/merge intake via `aigit_core::advance` outside `branch.lock`.
fn run_core_advance(store: &Store, main: &str, branch: &str, seen: Option<&str>) -> Result<Looked> {
    let msg = format!("aigit: 并入分支 {} 上的提交", store.main_branch);
    let ask = core_advance::Ask {
        commit: branch,
        expect_main: None,
        merge: true,
        message: Some(&msg),
        who: None,
    };
    match core_advance::advance(store, &ask) {
        Ok(ans) => {
            let new_main = ans["main"].as_str().unwrap_or(main).to_string();
            if let Some(_turn) = branch_lock(store, false)? {
                let already_told = note_matches_branch(store, branch);
                let back = (!already_told)
                    .then(|| moved_back(store, seen, branch))
                    .flatten();
                if remember(store, seen, branch).unwrap_or(false)
                    && let Some(old) = back
                {
                    warn_branch_rewritten(store, &old, branch);
                }
                let _ = forget_note(store);
            }
            let behind = (new_main != branch).then(|| (new_main, branch.to_string()));
            Ok(Looked { behind })
        }
        Err(e) if e.code == "conflict" => {
            let paths = crate::workdir::strings(&e.data["paths"]);
            note_advance_failure(store, main, branch, seen, "conflict", None, &paths, "")
        }
        Err(e) if e.code == "unrelated" => {
            note_advance_failure(store, main, branch, seen, "unrelated", None, &[], "")
        }
        Err(e) if e.code == "landing_outside" => note_advance_failure(
            store,
            main,
            branch,
            seen,
            "apart",
            Some("landing_outside"),
            &[],
            &e.message,
        ),
        Err(e) => Err(e),
    }
}

/// Run intake once (non-blocking when `!wait`). Returns `None` if `branch.lock` was busy.
pub(super) fn take_in(store: &Store, wait: bool, defer_rewrite: bool) -> Result<Option<Looked>> {
    let step = {
        let Some(_turn) = branch_lock(store, wait)? else {
            return Ok(None);
        };
        journal::recover(store)?;
        inspect_intake_locked(store, defer_rewrite)?
    };
    let looked = match step {
        IntakeStep::Done(looked) => looked,
        IntakeStep::Advance { main, branch, seen } => {
            run_core_advance(store, &main, &branch, seen.as_deref())?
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
pub(crate) fn ensure_intake_synced(store: &Store) -> Result<()> {
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(());
    };
    let Some(branch) = branch_at(store)? else {
        return Ok(());
    };
    if branch == main {
        return Ok(());
    }
    let seen = store.meta(&seen_key(store))?;
    if seen.as_deref() == Some(branch.as_str()) {
        return Ok(());
    }
    let _ = take_in(store, true, false)?;
    Ok(())
}
