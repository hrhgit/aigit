//! Deterministic queue pass (`QueueV3/Model.lean`):
//!
//! Runs under `queue.lock` with no external programs and no timers:
//! 1. Ensure each active entry has a candidate built on current `main` (or end it).
//! 2. If any required check said `fail` on the candidate or version, reject (`hook`).
//! 3. If every required check said `pass` on the candidate or version, atomically
//!    advance `refs/aigit/main`, reconcile, and restart from the head of the queue.
//! 4. Otherwise leave the entry in line.
use super::candidate::{self, BuildOutcome, Entry};
use super::state::{End, end_entry};
use super::{Kind, required_checks, verdicts};
use crate::error::{Error, Result};
use crate::merges::MergeBatch;
use crate::names::Who;
use crate::store::{MAIN, Store, event, failpoint, parsed, rows, test_pause};
use rusqlite::params;
use serde_json::json;

type RawRow = (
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

pub(super) fn entries(
    store: &Store,
    filter: &str,
    args: impl rusqlite::Params,
) -> Result<Vec<Entry>> {
    let sql = format!(
        "SELECT id, kind, change_id, version, reverts, target, upto, who,
                      message, files, candidate, main_at
               FROM queue WHERE {filter} ORDER BY id"
    );
    let raw: Vec<RawRow> = rows(&store.db, &sql, args)?;
    let mut out = Vec::with_capacity(raw.len());
    for (id, kind, change, version, reverts, target, upto, who, message, files, cand, main_at) in
        raw
    {
        out.push(Entry {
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
            verified: None,
            main_at,
        });
    }
    Ok(out)
}

/// Ask Git about all the waiting commits in one batch on this main.
fn verify_tips(store: &Store, active: &mut [Entry], main: &str) -> Result<()> {
    const PREFIX: &str = "refs/aigit/cand/";
    let names: Vec<_> = active
        .iter()
        .filter(|e| e.main_at.as_deref() == Some(main) && e.candidate.is_some())
        .map(|e| format!("{PREFIX}{}", e.id))
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    // Older bases may all differ. Include their immutable tree ids with
    // the candidate tree check instead of spawning rev-parse per base.
    let mut bases = Vec::new();
    if !store.git.has_library() {
        bases = crate::store::column(
            &store.db,
            "SELECT DISTINCT v.base FROM queue q JOIN versions v ON v.commit_sha=q.version
             WHERE q.outcome IS NULL AND q.kind='land' AND q.main_at=?1",
            [main],
        )?;
        bases.push(main.to_owned());
    }
    let mut tips = store.git.commit_tips(PREFIX, &names, &bases)?;
    for entry in active {
        if let Some(cand) = &entry.candidate {
            entry.verified = tips
                .remove(&format!("{PREFIX}{}", entry.id))
                .filter(|c| &c.sha == cand);
        }
    }
    Ok(())
}

/// Revalidate only the addressed candidate before interpreting a verdict.
/// Running a full pass here could land with a vote being withdrawn.
pub(super) fn recheck_target(store: &Store, commit: &str, main: &str) -> Result<()> {
    let filter = "outcome IS NULL AND (candidate=?1 OR (kind='land' AND version=?1))";
    let mut tree = None;
    let mut batch = MergeBatch::default();
    let mut active = entries(store, filter, [commit])?;
    verify_tips(store, &mut active, main)?;
    for mut entry in active {
        ensure_candidate(store, &mut entry, main, &mut tree, &mut batch)?;
    }
    if batch.has_pending() {
        store.write(|db| batch.flush(db))?;
    }
    Ok(())
}

/// Run the pass loop while the caller holds `queue.lock`.
/// `failpoint_prefix` is chosen by the two call sites in `request` (`"pass_before_at"`
/// for the opening pass, `"pass_at"` for the post-write pass).
/// When `fresh_config` is true, the caller already refreshed config and merge
/// rules under this `queue.lock` hold. Any un-flushed merge cache entries remain
/// in `batch` for the caller to flush outside `queue.lock`.
/// Returns `(final_main, main_moved_during_pass)`.
pub(crate) fn pass_locked(
    store: &Store,
    main: &str,
    failpoint_prefix: &str,
    batch: &mut MergeBatch,
    fresh_config: bool,
) -> Result<(String, bool)> {
    // Drop any cached git config snapshot before reading `aigit.preLand`: a
    // long-lived `Store` (e.g. `aigit events --wait` exiting into `finish()` or
    // `aigit queue wait`) must never bypass a newly added `pre-land` check.
    if !fresh_config {
        store.git.refresh_config();
        store.sync_merge_rules()?;
    }
    let required = required_checks(store)?;
    let mut cur_main = main.to_string();
    let mut main_moved = false;
    let mut land_idx: usize = 0;

    loop {
        let mut active = entries(store, "outcome IS NULL", [])?;
        if active.is_empty() {
            break;
        }
        verify_tips(store, &mut active, &cur_main)?;
        let mut main_tree: Option<String> = None;
        let mut restart = false;

        for mut entry in active {
            let Some(cand) = ensure_candidate(store, &mut entry, &cur_main, &mut main_tree, batch)?
            else {
                continue;
            };
            if reject_if_failed(store, &entry, &required, &cand, &cur_main)? {
                continue;
            }
            if !verdicts::all_pass(&store.db, &required, &cand, entry.version_for_verdict())? {
                continue;
            }
            match land_candidate(
                store,
                &entry,
                &cand,
                &cur_main,
                failpoint_prefix,
                &mut land_idx,
            )? {
                LandStep::Landed => {
                    let (next_main, news) = store.record_main_transition(
                        crate::store::MainTransition::after_land(entry.id),
                    )?;
                    cur_main = next_main;
                    main_moved |= news;
                    guard_landed_progress(store, &entry, &cand, &cur_main)?;
                    restart = true;
                    break;
                }
                LandStep::Raced => {
                    let (next_main, news) =
                        store.record_main_transition(crate::store::MainTransition::normal())?;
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

/// Hard anti-spin guard (K-11, R-23): only fires when `cur_main == cand`
/// (main was not externally rewritten away from `cand` between `update_and_drop`
/// and `record_main_transition`). If a landed revert left its target commit still live, or
/// a landed candidate failed to settle its own queue entry, end the entry with
/// error and stop immediately instead of spinning.
fn guard_landed_progress(store: &Store, entry: &Entry, cand: &str, cur_main: &str) -> Result<()> {
    if cur_main != cand {
        return Ok(());
    }
    if entry.kind == Kind::Revert
        && let Some(target) = entry.reverts.as_deref()
        && store.is_live_landing(target)?
    {
        let msg = format!(
            "撤回提交 {} 已落到主干，但目标落地 {} 仍被记为生效，停止排队",
            super::rollback::short(cand),
            super::rollback::short(target),
        );
        let detail = json!({"message": msg, "code": "reconcile", "infra": true});
        let _ = super::state::end_entry(
            store,
            entry.id,
            End {
                outcome: "rejected",
                reason: "error",
                detail: &detail,
                main_at: Some(cur_main),
            },
        );
        return crate::error::err("reconcile", msg);
    }
    let still_active = {
        #[cfg(feature = "native-store")]
        {
            super::native::is_active(&store.db, entry.id)?
        }
        #[cfg(not(feature = "native-store"))]
        {
            crate::store::one::<i64>(
                &store.db,
                "SELECT 1 FROM queue WHERE id=?1 AND outcome IS NULL",
                [entry.id],
            )?
            .is_some()
        }
    };
    if still_active {
        let msg = format!(
            "候选提交 {} 已落到主干，但排队条目 {} 未结算，停止排队",
            super::rollback::short(cand),
            entry.id,
        );
        let detail = json!({"message": msg, "code": "reconcile", "infra": true});
        let _ = super::state::end_entry(
            store,
            entry.id,
            End {
                outcome: "rejected",
                reason: "error",
                detail: &detail,
                main_at: Some(cur_main),
            },
        );
        return crate::error::err("reconcile", msg);
    }
    Ok(())
}

enum LandStep {
    Landed,
    Raced,
    Errored,
}

/// Step 1: keep an existing candidate only if its complete material still agrees.
fn ensure_candidate(
    store: &Store,
    entry: &mut Entry,
    cur_main: &str,
    main_tree: &mut Option<String>,
    batch: &mut MergeBatch,
) -> Result<Option<String>> {
    let old_cand = entry.candidate.clone();
    let tree = match main_tree {
        Some(t) => t.as_str(),
        None => {
            let t = store.git.tree_of(cur_main)?;
            main_tree.insert(t).as_str()
        }
    };
    let outcome = match candidate::evaluate(store, entry, cur_main, tree, batch) {
        Ok(outcome) => outcome,
        Err(error) => {
            end_with_error(store, entry, cur_main, &error)?;
            return Ok(None);
        }
    };
    match outcome {
        BuildOutcome::Ready(made) => {
            let cand_ref = format!("refs/aigit/cand/{}", entry.id);
            let verified = entry.verified.take();
            let ref_checked = verified.is_some();
            if let Some(cand) = old_cand.as_ref()
                && entry.main_at.as_deref() == Some(cur_main)
                && let Some(info) = verified.or_else(|| store.git.commit_info(cand).ok())
                && info.parents == [cur_main]
                && info.tree == made.merged.tree
                && info.author == made.who.ident()
                && info.message == made.message
            {
                // A missing ref can be repaired without changing the commit
                // or asking for verdicts a second time.
                if !ref_checked && store.git.ref_commit(&cand_ref)?.as_ref() != Some(cand) {
                    store
                        .git
                        .update_ref(&cand_ref, cand, None, None)?
                        .require_moved(&cand_ref)?;
                }
                return Ok(Some(cand.clone()));
            }
            let candidate = match candidate::commit_unique_candidate(store, entry, cur_main, &made)
            {
                Ok(candidate) => candidate,
                Err(error) => {
                    end_with_error(store, entry, cur_main, &error)?;
                    return Ok(None);
                }
            };
            store
                .git
                .update_ref(&cand_ref, &candidate, None, None)?
                .require_moved(&cand_ref)?;
            store.write(|db| {
                if batch.has_pending() {
                    batch.flush(db)?;
                }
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
            end_entry(
                store,
                entry.id,
                End {
                    outcome,
                    reason,
                    detail: &detail,
                    main_at: Some(cur_main),
                },
            )?;
            Ok(None)
        }
    }
}

/// Step 2: reject entry (`reason = "hook"`) if any required check says `fail`.
fn reject_if_failed(
    store: &Store,
    entry: &Entry,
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
    end_entry(
        store,
        entry.id,
        End {
            outcome: "rejected",
            reason: "hook",
            detail: &detail,
            main_at: Some(cur_main),
        },
    )?;
    Ok(true)
}

/// Step 3: atomically update `refs/aigit/main` to `cand` (dropping `refs/aigit/cand/<id>`).
fn land_candidate(
    store: &Store,
    entry: &Entry,
    cand: &str,
    cur_main: &str,
    failpoint_prefix: &str,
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
            end_with_error(store, entry, cur_main, &error)?;
            return Ok(LandStep::Errored);
        }
    }
    test_pause("runner_landed");
    failpoint("after_land");
    let idx = *land_idx;
    *land_idx += 1;
    failpoint(&format!("{failpoint_prefix}:{idx}"));
    Ok(LandStep::Landed)
}

fn end_with_error(store: &Store, entry: &Entry, cur_main: &str, error: &Error) -> Result<()> {
    let mut detail = json!({"message": error.message, "code": error.code, "infra": true});
    if !error.data.is_null() {
        detail["data"] = error.data.clone();
    }
    end_entry(
        store,
        entry.id,
        End {
            outcome: "rejected",
            reason: "error",
            detail: &detail,
            main_at: Some(cur_main),
        },
    )?;
    Ok(())
}
