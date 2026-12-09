//! Taking git commits from `refs/heads/<main>` into `refs/aigit/main`
//! via the single kernel primitive `aigit_core::advance` (W25), plus
//! power-cut reflog recovery and human rewrite (`reset`/`amend`) intake.
use super::branch::branch_lock;
use super::state::{
    Note, branch_at, branch_ref, forget_note, note_for, remember, seen_key, set_note,
};
use crate::githook::journal;
use aigit_core::advance as core_advance;
use aigit_core::error::Result;
use aigit_core::events::last_event;
use aigit_core::store::{MAIN, Store, test_pause};

/// Outcome of intake, carrying `refs/aigit/main` just read so `align` avoids a
/// redundant `ref_commit(MAIN)` lookup on the hot path (L3).
pub(super) struct Looked {
    pub main: Option<String>,
    pub behind: Option<(String, String)>,
    pub moved: bool,
}

enum IntakeStep {
    Done(Looked),
    Rewrote {
        main: String,
    },
    Advance {
        main: String,
        branch: String,
        seen: Option<String>,
    },
}

/// Inspect `refs/aigit/main` vs `refs/heads/<main>` inside `branch.lock`.
/// Forward/merge intake is returned as `IntakeStep::Advance` so `aigit_core::advance`
/// and `reconcile` run OUTSIDE `branch.lock` (W25).
fn inspect_intake_locked(store: &Store) -> Result<IntakeStep> {
    let git = &store.git;
    for _ in 0..4 {
        let seen = store.meta(&seen_key(store))?;
        test_pause("look");
        let Some(main) = git.ref_commit(MAIN)? else {
            return Ok(IntakeStep::Done(Looked {
                main: None,
                behind: None,
                moved: false,
            }));
        };
        let Some(branch) = branch_at(store)? else {
            return Ok(IntakeStep::Done(Looked {
                main: Some(main),
                behind: None,
                moved: false,
            }));
        };
        if main == branch {
            remember(store, seen.as_deref(), &branch)?;
            forget_note(store)?;
            return Ok(IntakeStep::Done(Looked {
                main: Some(main),
                behind: None,
                moved: false,
            }));
        }
        if seen.as_deref() == Some(branch.as_str()) {
            return Ok(IntakeStep::Done(Looked {
                main: Some(main.clone()),
                behind: Some((main, branch)),
                moved: false,
            }));
        }
        if seen.as_deref() == Some(main.as_str()) && !git.is_ancestor(&main, &branch)? {
            // Check reflog before treating as human reset: if the last branch reflog entry
            // was written by aigit (`-m "aigit: …"`), the branch ref write was lost on a
            // power cut -> re-advance instead of rewinding `refs/aigit/main`.
            if git.is_ancestor(&branch, &main)? {
                let last_msg = git.last_reflog_message(&branch_ref(store))?;
                if last_msg
                    .as_deref()
                    .is_some_and(|m| m.starts_with("aigit: "))
                {
                    remember(store, seen.as_deref(), &branch)?;
                    return Ok(IntakeStep::Done(Looked {
                        main: Some(main.clone()),
                        behind: Some((main, branch)),
                        moved: false,
                    }));
                }
            }
            if git
                .update_ref(MAIN, &branch, Some(&main), None)?
                .require_moved(MAIN)?
            {
                remember(store, seen.as_deref(), &branch)?;
                forget_note(store)?;
                return Ok(IntakeStep::Rewrote { main: branch });
            }
            continue;
        }
        if git.is_ancestor(&branch, &main)? {
            remember(store, seen.as_deref(), &branch)?;
            return Ok(IntakeStep::Done(Looked {
                main: Some(main.clone()),
                behind: Some((main, branch)),
                moved: false,
            }));
        }
        if note_for(store, &main, &branch).is_some() {
            return Ok(IntakeStep::Done(Looked {
                main: Some(main),
                behind: None,
                moved: false,
            }));
        }
        return Ok(IntakeStep::Advance { main, branch, seen });
    }
    Ok(IntakeStep::Done(Looked {
        main: git.ref_commit(MAIN)?,
        behind: None,
        moved: false,
    }))
}

fn note_advance_failure(
    store: &Store,
    main: &str,
    branch: &str,
    kind: &str,
    reason: Option<&str>,
    paths: &[String],
    why: &str,
) -> Result<Looked> {
    if let Some(_turn) = branch_lock(store, false)? {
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
    }
    Ok(Looked {
        main: Some(main.to_string()),
        behind: None,
        moved: false,
    })
}

/// Forward/merge intake via `aigit_core::advance` outside `branch.lock`.
fn run_core_advance(store: &Store, main: &str, branch: &str, seen: Option<&str>) -> Result<Looked> {
    let msg = format!("aigit: 并入分支 {} 上的提交", store.main_branch);
    let ask = core_advance::Ask {
        commit: branch,
        base: None,
        merge: true,
        landings: false,
        landings_from: None,
        message: Some(&msg),
        who: None,
    };
    match core_advance::advance(store, &ask) {
        Ok(ans) => {
            let new_main = ans["main"].as_str().unwrap_or(main).to_string();
            let advanced = ans["advanced"] == true;
            if let Some(_turn) = branch_lock(store, false)? {
                let _ = remember(store, seen, branch);
                let _ = forget_note(store);
            }
            let behind = (new_main != branch).then(|| (new_main.clone(), branch.to_string()));
            Ok(Looked {
                main: Some(new_main),
                behind,
                moved: advanced,
            })
        }
        Err(e) if e.code == "conflict" => {
            let paths = crate::workdir::strings(&e.data["paths"]);
            note_advance_failure(store, main, branch, "conflict", None, &paths, "")
        }
        Err(e) if e.code == "unrelated" => {
            note_advance_failure(store, main, branch, "unrelated", None, &[], "")
        }
        Err(e) if e.code == "landing_outside" => note_advance_failure(
            store,
            main,
            branch,
            "apart",
            Some("landing_outside"),
            &[],
            &e.message,
        ),
        Err(e) => Err(e),
    }
}

/// Run intake once (non-blocking when `!wait`). Returns `None` if `branch.lock` was busy.
pub(super) fn take_in(store: &Store, wait: bool) -> Result<Option<Looked>> {
    let step = {
        let Some(_turn) = branch_lock(store, wait)? else {
            return Ok(None);
        };
        journal::recover(store)?;
        inspect_intake_locked(store)?
    };
    let looked = match step {
        IntakeStep::Done(looked) => looked,
        IntakeStep::Rewrote { main } => {
            store.reconcile()?;
            store.durable_to(last_event(store)?)?;
            Looked {
                main: Some(main),
                behind: None,
                moved: true,
            }
        }
        IntakeStep::Advance { main, branch, seen } => {
            run_core_advance(store, &main, &branch, seen.as_deref())?
        }
    };
    Ok(Some(looked))
}

/// When a user-initiated command (`sync`/`abandon`) runs directly on the
/// `aigit.main` checkout, ensure any external move on `refs/heads/<main>`
/// (such as `git reset --hard`) was ingested even if `branch.lock` was busy
/// during `center()`'s non-blocking `align` (W01 #6).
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
    let _ = take_in(store, true)?;
    Ok(())
}
