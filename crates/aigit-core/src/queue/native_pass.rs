use super::candidate::{self, BuildOutcome, Entry};
use super::{Selection, required_checks};
use crate::error::{Error, Result};
use crate::merges::MergeBatch;
use crate::store::{MAIN, Store, event, failpoint, test_pause};
use serde_json::{Value, json};

fn entries(store: &Store) -> Result<Vec<Entry>> {
    super::native::entries(store, Selection::Active { head_only: false })
}

fn end_entry(
    store: &Store,
    entry: &Entry,
    outcome: &'static str,
    reason: &str,
    detail: &Value,
    main: &str,
) -> Result<()> {
    let moved = store.write(|db| {
        let Some((kind, change, version, candidate)) = super::native::end_fields(db, entry.id)?
        else {
            return Ok(false);
        };
        if let Some(candidate) = candidate {
            super::verdicts::delete_for_commit(db, &candidate)?;
        }
        let end = super::End {
            outcome,
            reason,
            detail,
            main_at: Some(main),
        };
        let moved = super::native::end(db, entry.id, &end)?;
        if moved != 0 {
            let mut data =
                json!({"entry": entry.id, "kind": kind, "version": version, "reason": reason});
            if !detail.is_null() {
                data["detail"] = detail.clone();
            }
            event(
                db,
                outcome,
                (!change.is_empty()).then_some(change.as_str()),
                data,
            )?;
        }
        Ok(moved != 0)
    })?;
    if moved {
        store.delete_candidate_ref(entry.id);
    }
    Ok(())
}

fn end_with_error(store: &Store, entry: &Entry, main: &str, error: &Error) -> Result<()> {
    let mut detail = json!({"message": error.message, "code": error.code, "infra": true});
    if !error.data.is_null() {
        detail["data"] = error.data.clone();
    }
    end_entry(store, entry, "rejected", "error", &detail, main)
}

fn ensure_candidate(
    store: &Store,
    entry: &mut Entry,
    main: &str,
    tree: &str,
    batch: &mut MergeBatch,
) -> Result<Option<String>> {
    let old = entry.candidate.clone();
    let outcome = match candidate::evaluate(store, entry, main, tree, batch) {
        Ok(x) => x,
        Err(e) => {
            end_with_error(store, entry, main, &e)?;
            return Ok(None);
        }
    };
    match outcome {
        BuildOutcome::Ended {
            outcome,
            reason,
            detail,
        } => {
            end_entry(store, entry, outcome, reason, &detail, main)?;
            Ok(None)
        }
        BuildOutcome::Ready(made) => {
            if let Some(cand) = old.as_deref()
                && entry.main_at.as_deref() == Some(main)
                && let Ok(info) = store.git.commit_info(cand)
                && info.parents == [main]
                && info.tree == made.merged.tree
                && info.author == made.who.ident()
                && info.message == made.message
            {
                return Ok(Some(cand.to_owned()));
            }
            let candidate = match candidate::commit_unique_candidate(store, entry, main, &made) {
                Ok(c) => c,
                Err(e) => {
                    end_with_error(store, entry, main, &e)?;
                    return Ok(None);
                }
            };
            let reference = format!("refs/aigit/cand/{}", entry.id);
            store
                .git
                .update_ref(&reference, &candidate, None, None)?
                .require_moved(&reference)?;
            store.write(|db| {
                if batch.has_pending() { batch.flush(db)?; }
                if let Some(old) = old.as_deref() { super::verdicts::delete_for_commit(db, old)?; }
                super::native::set_candidate(db, entry.id, &candidate, main)?;
                event(db, "candidate", entry.said_of(), json!({"entry":entry.id,"version":entry.version,"candidate":candidate,"main":main}))?;
                Ok(())
            })?;
            failpoint("after_candidate");
            entry.candidate = Some(candidate.clone());
            entry.main_at = Some(main.to_owned());
            Ok(Some(candidate))
        }
    }
}

pub(crate) fn recheck_target(store: &Store, commit: &str, main: &str) -> Result<()> {
    let mut batch = MergeBatch::default();
    let tree = store.git.tree_of(main)?;
    for mut entry in super::native::entries(store, super::Selection::Target(commit))? {
        let _ = ensure_candidate(store, &mut entry, main, &tree, &mut batch)?;
    }
    if batch.has_pending() {
        store.write(|db| batch.flush(db))?;
    }
    Ok(())
}

pub(crate) fn pass_locked(
    store: &Store,
    main: &str,
    prefix: &str,
    batch: &mut MergeBatch,
    fresh: bool,
) -> Result<(String, bool)> {
    if !fresh {
        store.git.refresh_config();
        store.sync_merge_rules()?;
    }
    let required = required_checks(store)?;
    let mut cur = main.to_owned();
    let mut moved = false;
    let mut land_idx = 0usize;
    loop {
        let active = entries(store)?;
        if active.is_empty() {
            break;
        }
        let tree = store.git.tree_of(&cur)?;
        let mut restart = false;
        for mut entry in active {
            let Some(candidate) = ensure_candidate(store, &mut entry, &cur, &tree, batch)? else {
                continue;
            };
            if let Some(fail) = super::verdicts::first_fail(
                &store.db,
                &required,
                &candidate,
                entry.version_for_verdict(),
            )? {
                let detail = super::verdicts::detail_from_verdict(&fail, Some(&candidate));
                end_entry(store, &entry, "rejected", "hook", &detail, &cur)?;
                continue;
            }
            if !super::verdicts::all_pass(
                &store.db,
                &required,
                &candidate,
                entry.version_for_verdict(),
            )? {
                continue;
            }
            failpoint("before_land");
            let reference = format!("refs/aigit/cand/{}", entry.id);
            let update = store
                .git
                .update_and_drop(MAIN, &candidate, &cur, &reference)?;
            if !update.require_moved(MAIN)? {
                continue;
            }
            test_pause("runner_landed");
            failpoint("after_land");
            failpoint(&format!("{prefix}:{land_idx}"));
            land_idx += 1;
            let (next, changed) =
                store.record_main_transition(crate::store::MainTransition::after_land(entry.id))?;
            cur = next;
            moved |= changed;
            restart = true;
            break;
        }
        if !restart {
            break;
        }
    }
    Ok((cur, moved))
}
