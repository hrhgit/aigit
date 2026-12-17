//! Native projection of Git's first-parent trunk history.
use super::history_diff::{LiveMap, emit_state_diff};
use super::landings;
use super::native::Version;
use super::trunk_step::{
    BatchPlan, BatchRevertSettle, PriorCommit, PriorTrunk, RevertSettleKind, eval_batch_parsed,
};
use super::{Connection, failpoint, now};
use crate::error::Result;
use crate::git::StepBatch;
use crate::message::CommitKind;
use crate::queue::{self, LandMatch};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) enum ReconcileMode {
    Incremental { fork_step: i64, undo: bool },
    FullRebuild,
}
pub(super) struct ApplyOutcome {
    pub(super) external: usize,
    pub(super) final_step: i64,
    pub(super) settled_ids: Vec<i64>,
    pub(super) state_changed: bool,
}

struct Prior<'a>(&'a Connection);
impl PriorTrunk for Prior<'_> {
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

pub(super) fn apply_reconcile(
    git: &crate::git::Git,
    db: &Connection,
    batches: &[StepBatch],
    mode: ReconcileMode,
    new_commits: Option<&[String]>,
    new_main: &str,
) -> Result<ApplyOutcome> {
    let full = matches!(mode, ReconcileMode::FullRebuild)
        || matches!(mode, ReconcileMode::Incremental { undo: true, .. });
    let start = match mode {
        ReconcileMode::Incremental { fork_step, .. } => fork_step,
        ReconcileMode::FullRebuild => 0,
    };
    let (before_known, before_all) = if full {
        landings::all_live_from_trunk(db)?
    } else {
        (BTreeMap::new(), BTreeMap::new())
    };
    if full {
        landings::clear_trunk(db)?;
    }
    let parsed: Vec<Vec<CommitKind>> = batches
        .iter()
        .map(|b| {
            b.commits
                .iter()
                .map(|c| git.commit_trailers(c).into_kind())
                .collect()
        })
        .collect();
    let new_set: Option<HashSet<&str>> =
        new_commits.map(|v| v.iter().map(String::as_str).collect());
    let mut step = start;
    let mut external = 0;
    let mut insert_prev = HashMap::new();
    let mut settles = Vec::new();
    let mut scope = BTreeSet::new();
    for (i, (batch, kinds)) in batches.iter().zip(parsed.iter()).enumerate() {
        step += 1;
        let plan = eval_batch_parsed(&Prior(db), batch, kinds, step, new_set.as_ref())?;
        landings::insert_positions(db, batch, step)?;
        let old_created: HashMap<String, i64> = before_known
            .iter()
            .map(|(commit, row)| (commit.clone(), row.created))
            .collect();
        landings::apply_plan_to_trunk(db, &plan, now(), &old_created)?;
        external += plan.external;
        for ins in &plan.inserts {
            insert_prev.insert(ins.main_commit.clone(), ins.prev_main.clone());
            scope.insert(ins.main_commit.clone());
        }
        scope.extend(plan.touched_commits.iter().cloned());
        settles.extend(plan.revert_settles);
        if i == 0 && batches.len() > 1 {
            failpoint("reconcile_mid_batch");
        }
    }
    let (after_known, after_all) = if full {
        landings::all_live_from_trunk(db)?
    } else {
        snapshot(db, &scope)?
    };
    let (settled_ids, land_events, rev_events) =
        settle_queue(db, &after_known, &insert_prev, &settles)?;
    let changed = emit_state_diff(
        db,
        &before_known,
        &before_all,
        &after_known,
        &after_all,
        &land_events,
        &rev_events,
        new_main,
        step,
    )?;
    Ok(ApplyOutcome {
        external,
        final_step: step,
        settled_ids,
        state_changed: changed || before_all != after_all,
    })
}

fn snapshot(
    db: &Connection,
    scope: &BTreeSet<String>,
) -> Result<(LiveMap, BTreeMap<String, String>)> {
    let mut known = BTreeMap::new();
    let mut all = BTreeMap::new();
    for id in scope {
        if let Some((row, is_known)) = landings::live_commit_snapshot(db, id)? {
            all.insert(id.clone(), row.change_id.clone());
            if is_known {
                known.insert(id.clone(), row);
            }
        }
    }
    Ok((known, all))
}

fn settle_queue(
    db: &Connection,
    after: &LiveMap,
    prev: &HashMap<String, Option<String>>,
    reverses: &[BatchRevertSettle],
) -> Result<(Vec<i64>, HashMap<String, i64>, HashMap<String, i64>)> {
    if !queue::has_active(db)? {
        return Ok((Vec::new(), HashMap::new(), HashMap::new()));
    }
    let mut ids = Vec::new();
    let mut lands = HashMap::new();
    let mut revs = HashMap::new();
    for rs in reverses {
        match &rs.kind {
            RevertSettleKind::Rollback { target, upto } => {
                let (p, xs) = queue::settle_landed(
                    db,
                    &rs.commit,
                    rs.prev_main.as_deref(),
                    LandMatch::Rollback { target, upto },
                )?;
                if let Some(id) = p {
                    revs.insert(rs.commit.clone(), id);
                }
                ids.extend(xs);
            }
            RevertSettleKind::Revert(targets) => {
                for target in targets {
                    let (p, xs) = queue::settle_landed(
                        db,
                        &rs.commit,
                        rs.prev_main.as_deref(),
                        LandMatch::Revert { landing: target },
                    )?;
                    if let Some(id) = p {
                        revs.entry(rs.commit.clone()).or_insert(id);
                    }
                    ids.extend(xs);
                }
            }
        }
    }
    let active = queue::active_keys(db, after)?;
    for (commit, row) in after {
        let key = (row.change_id.clone(), row.version.clone());
        if !active.candidates.contains(commit) && !active.lands.contains(&key) {
            continue;
        }
        let (p, xs) = queue::settle_landed(
            db,
            commit,
            prev.get(commit).and_then(Option::as_deref),
            LandMatch::Land {
                change: &row.change_id,
                version: &row.version,
            },
        )?;
        if let Some(id) = p {
            lands.insert(commit.clone(), id);
        }
        ids.extend(xs);
    }
    Ok((ids, lands, revs))
}
