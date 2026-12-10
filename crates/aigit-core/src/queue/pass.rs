//! Deterministic queue pass (`docs/plan-queue.md` steps 1–4, `QueueV3/Model.lean`).
//!
//! Runs under `queue.lock` with no external programs and no timers:
//! 1. Ensure each active entry has a candidate built on current `main` (or end it).
//! 2. If any required check said `fail` on the candidate or version, reject (`hook`).
//! 3. If every required check said `pass` on the candidate or version, atomically
//!    advance `refs/aigit/main`, reconcile, and restart from the head of the queue.
//! 4. Otherwise leave the entry in line.
use super::candidate::{self, ActiveEntry, BuildOutcome};
use super::state::{End, end_entry_in};
use super::{Kind, delete_cand_ref, required_checks, verdicts};
use crate::error::{Error, Result};
use crate::names::Who;
use crate::platform::LockGuard;
use crate::store::{MAIN, Store, event, failpoint, parsed, rows, test_pause};
use rusqlite::params;
use serde_json::json;

/// Whether `pass_locked` is running before or after the triggering write (used
/// to fire distinct crash failpoints `pass_before_at:<idx>` vs `pass_at:<idx>`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PassPhase {
    Before,
    After,
}

type RawActiveRow = (
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    i64,
    Option<String>,
    Option<String>,
);

fn load_active(store: &Store) -> Result<Vec<ActiveEntry>> {
    let sql = "SELECT id, kind, change_id, version, reverts, target, upto, who,
                      message, files, candidate, main_at
               FROM queue WHERE outcome IS NULL ORDER BY id";
    let raw: Vec<RawActiveRow> = rows(&store.db, sql, [])?;
    let mut out = Vec::with_capacity(raw.len());
    for (id, kind, change, version, reverts, target, upto, who, message, files, cand, main_at) in
        raw
    {
        out.push(ActiveEntry {
            id,
            kind: Kind::parse(&kind)?,
            change,
            version,
            reverts,
            target,
            upto,
            who: who.and_then(|s| Who::from_json(&parsed(s))),
            message,
            files,
            candidate: cand,
            main_at,
        });
    }
    Ok(out)
}

/// Run the pass loop while the caller holds `queue.lock`.
/// Returns `(final_main, main_moved_during_pass)`.
pub(crate) fn pass_locked(store: &Store, main: &str, phase: PassPhase) -> Result<(String, bool)> {
    let required = required_checks(store)?;
    let mut cur_main = main.to_string();
    let mut main_moved = false;
    let mut land_idx: usize = 0;

    loop {
        let active = load_active(store)?;
        if active.is_empty() {
            break;
        }
        let mut main_tree: Option<String> = None;
        let mut restart = false;

        for mut entry in active {
            let Some(cand) = ensure_candidate(store, &mut entry, &cur_main, &mut main_tree)? else {
                continue;
            };
            if reject_if_failed(store, &entry, &required, &cand, &cur_main)? {
                continue;
            }
            if !verdicts::all_pass(&store.db, &required, &cand, entry.version_for_verdict())? {
                continue;
            }
            match land_candidate(store, &entry, &cand, &cur_main, phase, &mut land_idx)? {
                LandStep::Landed | LandStep::Raced => {
                    let (next_main, news) = store.record_main()?;
                    cur_main = next_main;
                    main_moved |= news;
                    restart = true;
                    break;
                }
                LandStep::Errored => continue,
            }
        }
        if !restart {
            break;
        }
    }
    Ok((cur_main, main_moved))
}

enum LandStep {
    Landed,
    Raced,
    Errored,
}

/// Step 1: keep existing candidate if built on `cur_main`, else rebuild it (or end entry).
fn ensure_candidate(
    store: &Store,
    entry: &mut ActiveEntry,
    cur_main: &str,
    main_tree: &mut Option<String>,
) -> Result<Option<String>> {
    if let Some(cand) = &entry.candidate
        && entry.main_at.as_deref() == Some(cur_main)
    {
        return Ok(Some(cand.clone()));
    }
    let old_cand = entry.candidate.clone();
    let tree = match main_tree {
        Some(t) => t.as_str(),
        None => {
            let t = store.git.tree_of(cur_main)?;
            main_tree.insert(t).as_str()
        }
    };
    let outcome = match candidate::build(store, entry, cur_main, tree) {
        Ok(outcome) => outcome,
        Err(error) => {
            end_with_error(store, entry, old_cand.as_deref(), cur_main, &error)?;
            return Ok(None);
        }
    };
    match outcome {
        BuildOutcome::Ready(candidate) => {
            let cand_ref = format!("refs/aigit/cand/{}", entry.id);
            store
                .git
                .update_ref(&cand_ref, &candidate, None, None)?
                .require_moved(&cand_ref)?;
            store.write(|db| {
                if let Some(old) = old_cand.as_deref() {
                    verdicts::delete_for_commit(db, old)?;
                }
                db.execute(
                    "UPDATE queue SET candidate=?2, main_at=?3, attempts=attempts+1
                     WHERE id=?1 AND outcome IS NULL",
                    params![entry.id, candidate, cur_main],
                )?;
                let data = json!({
                    "entry": entry.id,
                    "version": entry.version,
                    "candidate": candidate,
                    "main": cur_main,
                });
                event(db, "candidate", entry.said_of(), data)?;
                Ok(())
            })?;
            failpoint("after_candidate");
            entry.candidate = Some(candidate.clone());
            entry.main_at = Some(cur_main.to_string());
            Ok(Some(candidate))
        }
        BuildOutcome::Ended {
            outcome,
            reason,
            detail,
        } => {
            end_and_clean(
                store,
                entry,
                old_cand.as_deref(),
                End {
                    outcome,
                    reason,
                    detail: &detail,
                    main_at: Some(cur_main),
                    clear_candidate: true,
                },
            )?;
            Ok(None)
        }
    }
}

/// Step 2: reject entry (`reason = "hook"`) if any required check says `fail`.
fn reject_if_failed(
    store: &Store,
    entry: &ActiveEntry,
    required: &[String],
    cand: &str,
    cur_main: &str,
) -> Result<bool> {
    let Some(fail_row) =
        verdicts::first_fail(&store.db, required, cand, entry.version_for_verdict())?
    else {
        return Ok(false);
    };
    let detail = verdicts::detail_from_verdict(&fail_row, Some(cand));
    end_and_clean(
        store,
        entry,
        Some(cand),
        End {
            outcome: "rejected",
            reason: "hook",
            detail: &detail,
            main_at: Some(cur_main),
            clear_candidate: false,
        },
    )?;
    Ok(true)
}

/// Step 3: atomically update `refs/aigit/main` to `cand` (dropping `refs/aigit/cand/<id>`).
fn land_candidate(
    store: &Store,
    entry: &ActiveEntry,
    cand: &str,
    cur_main: &str,
    phase: PassPhase,
    land_idx: &mut usize,
) -> Result<LandStep> {
    failpoint("before_land");
    let cand_ref = format!("refs/aigit/cand/{}", entry.id);
    let moved = (|| -> Result<bool> {
        let updated = store.git.update_and_drop(MAIN, cand, cur_main, &cand_ref)?;
        if matches!(updated, crate::git::RefUpdate::AlreadyThere) {
            store.git.delete_ref(&cand_ref);
        }
        updated.require_moved(MAIN)
    })();
    match moved {
        Ok(true) => {}
        Ok(false) => return Ok(LandStep::Raced),
        Err(error) => {
            end_with_error(store, entry, Some(cand), cur_main, &error)?;
            return Ok(LandStep::Errored);
        }
    }
    test_pause("runner_landed");
    failpoint("after_land");
    let idx = *land_idx;
    *land_idx += 1;
    let point = match phase {
        PassPhase::Before => format!("pass_before_at:{idx}"),
        PassPhase::After => format!("pass_at:{idx}"),
    };
    failpoint(&point);
    Ok(LandStep::Landed)
}

fn end_and_clean(
    store: &Store,
    entry: &ActiveEntry,
    drop_verdicts_commit: Option<&str>,
    end: End<'_>,
) -> Result<()> {
    let outcome = end.outcome;
    let reason = end.reason;
    let detail = end.detail.clone();
    store.write(|db| {
        if let Some(c) = drop_verdicts_commit {
            verdicts::delete_for_commit(db, c)?;
        }
        if end_entry_in(db, entry.id, end)? {
            let data = json!({
                "entry": entry.id,
                "kind": entry.kind.as_str(),
                "version": entry.version,
                "reason": reason,
                "detail": detail,
            });
            event(db, outcome, entry.said_of(), data)?;
        }
        Ok(())
    })?;
    delete_cand_ref(store, entry.id);
    Ok(())
}

fn end_with_error(
    store: &Store,
    entry: &ActiveEntry,
    old_cand: Option<&str>,
    cur_main: &str,
    error: &Error,
) -> Result<()> {
    let mut detail = json!({"message": error.message, "code": error.code, "infra": true});
    if !error.data.is_null() {
        detail["data"] = error.data.clone();
    }
    end_and_clean(
        store,
        entry,
        old_cand,
        End {
            outcome: "rejected",
            reason: "error",
            detail: &detail,
            main_at: Some(cur_main),
            clear_candidate: true,
        },
    )
}

/// Run a queue pass after `Store::reconcile` observed new commits on main.
/// Acquires `queue.lock`, reconciles again under lock, runs `pass_locked`, and
/// returns the final main commit.
pub(crate) fn pass_after_reconcile(store: &Store) -> Result<String> {
    let _lock = LockGuard::take(&store.dir.join("queue.lock"))?;
    let (main, _) = store.record_main()?;
    let (final_main, _) = pass_locked(store, &main, PassPhase::After)?;
    Ok(final_main)
}
