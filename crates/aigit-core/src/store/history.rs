//! Applying `trunk_step::eval_batch_parsed` plans to SQLite `trunk_landings`,
//! projecting legacy `landings`/`reverted`, settling active queue entries,
//! and emitting per-landing-commit state-diff events and change reopens.
use super::db::rows;
use super::history_diff::{LiveMap, emit_state_diff};
use super::landings;
use super::trunk_step::{
    BatchPlan, BatchRevertSettle, PriorCommit, PriorTrunk, RevertSettleKind, eval_batch_parsed,
    parse_batch_kinds,
};
use super::{failpoint, now};
use crate::error::Result;
use crate::git::StepBatch;
use crate::message::CommitKind;
use crate::queue::{self, LandMatch};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// How `apply_reconcile` updates `trunk_landings`: either incremental from a
/// trusted trunk watermark or the single unified full-rebuild path.
pub(super) enum ReconcileMode {
    Incremental { fork_step: i64, undo: bool },
    FullRebuild { preserve_created: bool },
}

/// Summary returned to `store/reconcile.rs` after applying batches inside a write tx.
pub(super) struct ApplyOutcome {
    pub(super) external: usize,
    pub(super) final_step: i64,
    pub(super) settled_ids: Vec<i64>,
    pub(super) state_changed: bool,
}

struct DbPriorTrunk<'a>(&'a Connection);

impl PriorTrunk for DbPriorTrunk<'_> {
    fn commit_info(&self, commit: &str) -> Result<Option<PriorCommit>> {
        Ok(
            landings::commit_landing(self.0, commit)?.map(|c| PriorCommit {
                change_id: c.change_id,
                version: c.version,
                reverted_by: c.reverted_by,
            }),
        )
    }

    fn has_version(&self, change: &str, version: &str) -> Result<bool> {
        landings::has_version(self.0, change, version)
    }
}

/// Apply `batches` to `trunk_landings`, update transitional legacy tables,
/// settle active queue entries, and emit state-diff `landed`/`reverted` events.
pub(super) fn apply_reconcile(
    db: &Connection,
    batches: &[StepBatch],
    mode: ReconcileMode,
    new_commits: Option<&[String]>,
    new_main: &str,
) -> Result<ApplyOutcome> {
    let new_set: Option<HashSet<&str>> =
        new_commits.map(|ids| ids.iter().map(String::as_str).collect());
    let (is_full, preserve_created, start_step) = match mode {
        ReconcileMode::Incremental { fork_step, .. } => (false, false, fork_step),
        ReconcileMode::FullRebuild { preserve_created } => (true, preserve_created, 0),
    };

    // Parse commit trailers ONCE per commit across the entire request (R-38).
    let parsed_batches: Vec<Vec<CommitKind>> = batches.iter().map(parse_batch_kinds).collect();

    let before = capture_before(db, batches, &parsed_batches, &mode)?;
    let mut scope_commits = before.scope_commits;
    let (old_created, old_rev_created) = if is_full && preserve_created {
        capture_created(db)?
    } else {
        (HashMap::new(), HashMap::new())
    };

    match mode {
        ReconcileMode::Incremental {
            fork_step,
            undo: true,
        } => undo_above_step(db, fork_step)?,
        ReconcileMode::FullRebuild { .. } => {
            db.execute("DELETE FROM trunk_landings", [])?;
        }
        ReconcileMode::Incremental { undo: false, .. } => {}
    }

    let ts = now();
    let mut external = 0usize;
    let mut all_revert_settles = Vec::new();
    let mut insert_prev_main: HashMap<String, Option<String>> = HashMap::new();
    let mut cur_step = start_step;

    for (i, (batch, kinds)) in batches.iter().zip(&parsed_batches).enumerate() {
        cur_step = start_step + (i as i64) + 1;
        let plan = eval_batch_parsed(&DbPriorTrunk(db), batch, kinds, cur_step, new_set.as_ref())?;
        external += plan.external;
        apply_plan_to_trunk(db, &plan, ts, &old_created)?;
        if !is_full {
            landings::project_batch_delta(db, &plan, ts)?;
        }
        for ins in &plan.inserts {
            insert_prev_main.insert(ins.main_commit.clone(), ins.prev_main.clone());
        }
        all_revert_settles.extend(plan.revert_settles);
        scope_commits.extend(plan.touched_commits);
        if i == 0 && batches.len() > 1 {
            failpoint("reconcile_mid_batch");
        }
    }

    if is_full {
        let rev_map = preserve_created.then_some(&old_rev_created);
        landings::project_full(db, rev_map)?;
    }

    let (after_known, after_all) = capture_after(db, is_full, &scope_commits)?;
    let (settled_ids, land_entries, rev_entries) =
        settle_queue(db, &after_known, &insert_prev_main, &all_revert_settles)?;

    let diff_changed = emit_state_diff(
        db,
        &before.known_live,
        &before.all_live,
        &after_known,
        &after_all,
        &land_entries,
        &rev_entries,
        new_main,
        cur_step,
    )?;

    let state_changed = diff_changed || !settled_ids.is_empty() || before.all_live != after_all;
    Ok(ApplyOutcome {
        external,
        final_step: cur_step,
        settled_ids,
        state_changed,
    })
}

struct BeforeSnapshot {
    known_live: LiveMap,
    all_live: BTreeMap<String, String>,
    scope_commits: BTreeSet<String>,
}

fn capture_before(
    db: &Connection,
    batches: &[StepBatch],
    parsed_batches: &[Vec<CommitKind>],
    mode: &ReconcileMode,
) -> Result<BeforeSnapshot> {
    match mode {
        ReconcileMode::FullRebuild { .. } => {
            // What readers already observed (`landings` minus `reverted`) is the
            // unified baseline for known events; union with live `trunk_landings`
            // (including pending landings) tracks reopen transitions.
            let known_live = landings::announced_known_live(db)?;
            let (_, mut all_live) = landings::all_live_from_trunk(db)?;
            for (mc, row) in &known_live {
                all_live
                    .entry(mc.clone())
                    .or_insert_with(|| row.change_id.clone());
            }
            Ok(BeforeSnapshot {
                known_live,
                all_live,
                scope_commits: BTreeSet::new(),
            })
        }
        ReconcileMode::Incremental { fork_step, undo } => {
            let mut scope = collect_batch_commits(batches, parsed_batches);
            if *undo {
                scope.extend(landings::commits_above_step(db, *fork_step)?);
            }
            let (known_live, all_live) = snapshot_commits(db, &scope)?;
            Ok(BeforeSnapshot {
                known_live,
                all_live,
                scope_commits: scope,
            })
        }
    }
}

fn collect_batch_commits(
    batches: &[StepBatch],
    parsed_batches: &[Vec<CommitKind>],
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for (batch, kinds) in batches.iter().zip(parsed_batches) {
        for (c, kind) in batch.commits.iter().zip(kinds) {
            match kind {
                CommitKind::Outside => {}
                CommitKind::Landing { .. } => {
                    out.insert(c.id.clone());
                }
                CommitKind::Revert { reverts, .. } | CommitKind::Rollback { reverts, .. } => {
                    for t in reverts {
                        out.insert(t.clone());
                    }
                }
            }
        }
    }
    out
}

fn snapshot_commits(
    db: &Connection,
    commits: &BTreeSet<String>,
) -> Result<(LiveMap, BTreeMap<String, String>)> {
    let mut known_live = LiveMap::new();
    let mut all_live = BTreeMap::new();
    for mc in commits {
        if let Some((snap, is_known)) = landings::live_commit_snapshot(db, mc)? {
            all_live.insert(mc.clone(), snap.change_id.clone());
            if is_known {
                known_live.insert(mc.clone(), snap);
            }
        }
    }
    Ok((known_live, all_live))
}

fn capture_after(
    db: &Connection,
    is_full: bool,
    scope: &BTreeSet<String>,
) -> Result<(LiveMap, BTreeMap<String, String>)> {
    if is_full {
        landings::all_live_from_trunk(db)
    } else {
        snapshot_commits(db, scope)
    }
}

fn capture_created(db: &Connection) -> Result<(HashMap<String, i64>, HashMap<String, i64>)> {
    let landings_ts: HashMap<String, i64> =
        rows::<(String, i64)>(db, "SELECT main_commit, created FROM landings", [])?
            .into_iter()
            .collect();
    let rev_ts: HashMap<String, i64> =
        rows::<(String, i64)>(db, "SELECT landing, created FROM reverted", [])?
            .into_iter()
            .collect();
    Ok((landings_ts, rev_ts))
}

fn undo_above_step(db: &Connection, fork_step: i64) -> Result<()> {
    landings::project_undo_above_step(db, fork_step)?;
    db.prepare_cached("DELETE FROM trunk_landings WHERE step_no>?1")?
        .execute([fork_step])?;
    db.prepare_cached(
        "UPDATE trunk_landings
         SET reverted_by=NULL, reverted_step=NULL, reverted_ord=NULL, reverted_intent=NULL
         WHERE reverted_step>?1",
    )?
    .execute([fork_step])?;
    Ok(())
}

fn apply_plan_to_trunk(
    db: &Connection,
    plan: &BatchPlan,
    ts: i64,
    old_created: &HashMap<String, i64>,
) -> Result<()> {
    let mut ins_stmt = db.prepare_cached(
        "INSERT OR REPLACE INTO trunk_landings(
           main_commit, change_id, version, step_no, batch_ord, on_first_parent,
           reverted_by, reverted_step, reverted_ord, reverted_intent,
           created, name, email, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
    )?;
    for ins in &plan.inserts {
        let created = old_created.get(&ins.main_commit).copied().unwrap_or(ts);
        ins_stmt.execute(params![
            ins.main_commit,
            ins.change_id,
            ins.version,
            ins.step_no,
            ins.batch_ord,
            i64::from(ins.on_first_parent),
            ins.reverted_by,
            ins.reverted_step,
            ins.reverted_ord,
            ins.reverted_intent,
            created,
            ins.who.name,
            ins.who.email,
            ins.who.machine,
            ins.who.machine_id,
            ins.who.agent,
        ])?;
    }
    let mut cr_stmt = db.prepare_cached(
        "UPDATE trunk_landings
         SET reverted_by=?2, reverted_step=?3, reverted_ord=?4, reverted_intent=?5
         WHERE main_commit=?1 AND reverted_by IS NULL",
    )?;
    for cr in &plan.prior_commit_reverts {
        cr_stmt.execute(params![
            cr.target,
            cr.reverted_by,
            cr.reverted_step,
            cr.reverted_ord,
            cr.reverted_intent,
        ])?;
    }
    Ok(())
}

type SettleSummary = (Vec<i64>, HashMap<String, i64>, HashMap<String, i64>);

fn settle_queue(
    db: &Connection,
    after_known: &LiveMap,
    insert_prev_main: &HashMap<String, Option<String>>,
    revert_settles: &[BatchRevertSettle],
) -> Result<SettleSummary> {
    if !queue::has_active(db)? {
        return Ok((Vec::new(), HashMap::new(), HashMap::new()));
    }
    let mut settled_ids = Vec::new();
    let mut rev_entries = HashMap::new();
    for rs in revert_settles {
        match &rs.kind {
            RevertSettleKind::Rollback { target, upto } => {
                let (pref, ids) = queue::settle_landed(
                    db,
                    &rs.commit,
                    rs.prev_main.as_deref(),
                    LandMatch::Rollback { target, upto },
                )?;
                if let Some(id) = pref {
                    rev_entries.insert(rs.commit.clone(), id);
                }
                settled_ids.extend(ids);
            }
            RevertSettleKind::Revert(targets) => {
                for target in targets {
                    let (pref, ids) = queue::settle_landed(
                        db,
                        &rs.commit,
                        rs.prev_main.as_deref(),
                        LandMatch::Revert { landing: target },
                    )?;
                    if let Some(id) = pref {
                        rev_entries.entry(rs.commit.clone()).or_insert(id);
                    }
                    settled_ids.extend(ids);
                }
            }
        }
    }
    let mut land_entries = HashMap::new();
    for (mc, row) in after_known {
        let prev = insert_prev_main.get(mc).and_then(Option::as_deref);
        let (pref, ids) = queue::settle_landed(
            db,
            mc,
            prev,
            LandMatch::Land {
                change: &row.change_id,
                version: &row.version,
            },
        )?;
        if let Some(id) = pref {
            land_entries.insert(mc.clone(), id);
        }
        settled_ids.extend(ids);
    }
    Ok((settled_ids, land_entries, rev_entries))
}
