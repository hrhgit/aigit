//! Applying `trunk_step::eval_batch_parsed` plans to SQLite `trunk_landings`,
//! settling active queue entries, and emitting per-landing-commit state-diff
//! events and change reopens.
use super::history_diff::{LiveMap, emit_state_diff};
use super::landings;
use super::trunk_step::{
    BatchPlan, BatchRevertSettle, PriorCommit, PriorTrunk, RevertSettleKind, eval_batch_parsed,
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
#[derive(Clone, Copy)]
pub(super) enum ReconcileMode<'a> {
    Incremental {
        fork_step: i64,
        undo: bool,
    },
    /// `upgrade`: rebuilding while a data directory is upgraded; see `OldRecords`.
    FullRebuild {
        upgrade: Option<&'a OldRecords>,
    },
}

/// What an upgraded data directory's old tables had told readers: each
/// landing's time, and the known landings still live. The rebuild keeps the
/// times and diffs against `live`, so readers get `landed`/`reverted` only
/// where the facts from git differ from what they were told.
pub(super) struct OldRecords {
    pub(super) created: HashMap<String, i64>,
    pub(super) live: LiveMap,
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

/// Apply `batches` to `trunk_landings`, settle active queue entries, and emit
/// state-diff `landed`/`reverted` events.
pub(super) fn apply_reconcile(
    git: &crate::git::Git,
    db: &Connection,
    batches: &[StepBatch],
    mode: ReconcileMode<'_>,
    new_commits: Option<&[String]>,
    new_main: &str,
) -> Result<ApplyOutcome> {
    // Anything but a plain step forward rebuilds up to the tip these facts
    // were last recorded for as one transition, then takes the steps after
    // it one at a time, so each step's events keep their own order.
    let prefix_len = match mode {
        ReconcileMode::Incremental { undo: false, .. } => 0,
        _ => {
            let marked = super::meta_get(db, super::reconcile::TRUNK_MAIN)?;
            let observed = marked.or(super::meta_get(db, "last_main")?);
            observed
                .as_ref()
                .and_then(|old| {
                    batches
                        .iter()
                        .position(|b| b.commits.iter().any(|c| c.id == *old))
                })
                .map_or(batches.len(), |i| i + 1)
        }
    };
    let parsed: Vec<_> = batches
        .iter()
        .map(|b| {
            b.commits
                .iter()
                .map(|c| git.commit_trailers(c).into_kind())
                .collect::<Vec<_>>()
        })
        .collect();
    // A candidate which is already reverted at the observed tip must stay in the
    // queue. Its intermediate landed/reverted events still belong to their steps.
    let mut retracted = HashMap::new();
    if queue::has_active(db)? {
        for (index, step) in parsed.iter().enumerate() {
            for kind in step {
                if let CommitKind::Revert { reverts, .. } | CommitKind::Rollback { reverts, .. } =
                    kind
                {
                    retracted.extend(reverts.iter().map(|r| (r.as_str(), index)));
                }
            }
        }
    }
    let (prefix, forward) = batches.split_at(prefix_len);
    let (prefix_kinds, forward_kinds) = parsed.split_at(prefix_len);
    let new_set: Option<HashSet<&str>> =
        new_commits.map(|ids| ids.iter().map(String::as_str).collect());
    let mut outcome = match mode {
        ReconcileMode::Incremental {
            fork_step,
            undo: false,
        } => ApplyOutcome {
            external: 0,
            final_step: fork_step,
            settled_ids: Vec::new(),
            state_changed: false,
        },
        _ => apply_transition(
            db,
            prefix,
            prefix_kinds,
            (&retracted, prefix_len.saturating_sub(1)),
            mode,
            new_set.as_ref(),
            prefix.last().map_or(new_main, |b| &b.tip_id),
        )?,
    };
    for (i, batch) in forward.iter().enumerate() {
        let mode = ReconcileMode::Incremental {
            fork_step: outcome.final_step,
            undo: false,
        };
        let step = apply_transition(
            db,
            std::slice::from_ref(batch),
            std::slice::from_ref(&forward_kinds[i]),
            (&retracted, prefix_len + i),
            mode,
            new_set.as_ref(),
            &batch.tip_id,
        )?;
        outcome.final_step = step.final_step;
        outcome.external += step.external;
        outcome.state_changed |= step.state_changed;
        outcome.settled_ids.extend(step.settled_ids);
        if i == 0 && forward.len() > 1 {
            failpoint("reconcile_mid_batch");
        }
    }
    Ok(outcome)
}

fn apply_transition(
    db: &Connection,
    batches: &[StepBatch],
    parsed_batches: &[Vec<CommitKind>],
    retracted: (&HashMap<&str, usize>, usize),
    mode: ReconcileMode<'_>,
    new_set: Option<&HashSet<&str>>,
    new_main: &str,
) -> Result<ApplyOutcome> {
    let (is_full, upgrade, start_step) = match mode {
        ReconcileMode::Incremental { fork_step, .. } => (false, None, fork_step),
        ReconcileMode::FullRebuild { upgrade } => (true, upgrade, 0),
    };

    let before = capture_before(db, batches, parsed_batches, &mode)?;
    let mut scope_commits = before.scope_commits;

    // A landing found again keeps the time it was first recorded (M-17):
    // the rows about to go, or what the old tables said on an upgrade.
    let mut created = match mode {
        ReconcileMode::Incremental { undo: false, .. } => HashMap::new(),
        _ => landing_times_above(db, start_step)?,
    };
    if let Some(old) = upgrade {
        created.extend(old.created.iter().map(|(k, v)| (k.clone(), *v)));
    }

    match mode {
        ReconcileMode::Incremental {
            fork_step,
            undo: true,
        } => undo_above_step(db, fork_step)?,
        ReconcileMode::FullRebuild { .. } => {
            db.execute("DELETE FROM trunk_landings", [])?;
            db.execute("DELETE FROM trunk_positions", [])?;
        }
        ReconcileMode::Incremental { undo: false, .. } => {}
    }

    let ts = now();
    let mut external = 0usize;
    let mut all_revert_settles = Vec::new();
    let mut insert_prev_main: HashMap<String, Option<String>> = HashMap::new();
    let mut cur_step = start_step;

    for (i, (batch, kinds)) in batches.iter().zip(parsed_batches).enumerate() {
        cur_step = start_step + (i as i64) + 1;
        let plan = eval_batch_parsed(&DbPriorTrunk(db), batch, kinds, cur_step, new_set)?;
        let mut position = db.prepare_cached(
            "INSERT INTO trunk_positions(sha, step, first_parent) VALUES(?1,?2,?3)",
        )?;
        for commit in &batch.commits {
            position.execute(params![commit.id, cur_step, commit.id == batch.tip_id])?;
        }
        external += plan.external;
        apply_plan_to_trunk(db, &plan, ts, &created)?;
        for ins in &plan.inserts {
            insert_prev_main.insert(ins.main_commit.clone(), ins.prev_main.clone());
        }
        all_revert_settles.extend(plan.revert_settles);
        scope_commits.extend(plan.touched_commits);
        if i == 0 && batches.len() > 1 {
            failpoint("reconcile_mid_batch");
        }
    }

    let (after_known, after_all) = capture_after(db, is_full, &scope_commits)?;
    let (settled_ids, land_entries, rev_entries) = settle_queue(
        db,
        &after_known,
        &insert_prev_main,
        &all_revert_settles,
        retracted,
    )?;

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
    mode: &ReconcileMode<'_>,
) -> Result<BeforeSnapshot> {
    match mode {
        ReconcileMode::FullRebuild { upgrade: Some(old) } => Ok(BeforeSnapshot {
            known_live: old.live.clone(),
            all_live: old
                .live
                .iter()
                .map(|(mc, row)| (mc.clone(), row.change_id.clone()))
                .collect(),
            scope_commits: BTreeSet::new(),
        }),
        ReconcileMode::FullRebuild { upgrade: None } => {
            let (known_live, all_live) = landings::all_live_from_trunk(db)?;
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

fn undo_above_step(db: &Connection, fork_step: i64) -> Result<()> {
    db.execute("DELETE FROM trunk_positions WHERE step>?1", [fork_step])?;
    db.prepare_cached("DELETE FROM trunk_landings WHERE step_no>?1")?
        .execute([fork_step])?;
    db.prepare_cached(
        "UPDATE trunk_landings
         SET reverted_by=NULL, reverted_step=NULL, reverted_ord=NULL
         WHERE reverted_step>?1",
    )?
    .execute([fork_step])?;
    Ok(())
}

fn landing_times_above(db: &Connection, step: i64) -> Result<HashMap<String, i64>> {
    let mut stmt =
        db.prepare_cached("SELECT main_commit, created FROM trunk_landings WHERE step_no>?1")?;
    let rows = stmt.query_map([step], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn apply_plan_to_trunk(
    db: &Connection,
    plan: &BatchPlan,
    ts: i64,
    old_created: &HashMap<String, i64>,
) -> Result<()> {
    let mut ins_stmt = db.prepare_cached(
        "INSERT INTO trunk_landings(
           main_commit, change_id, version, step_no, batch_ord, on_first_parent,
           reverted_by, reverted_step, reverted_ord,
           created, name, email, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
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
         SET reverted_by=?2, reverted_step=?3, reverted_ord=?4
         WHERE main_commit=?1 AND reverted_by IS NULL",
    )?;
    for cr in &plan.prior_commit_reverts {
        cr_stmt.execute(params![
            cr.target,
            cr.reverted_by,
            cr.reverted_step,
            cr.reverted_ord,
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
    retracted: (&HashMap<&str, usize>, usize),
) -> Result<SettleSummary> {
    if !queue::has_active(db)? {
        return Ok((Vec::new(), HashMap::new(), HashMap::new()));
    }
    // Only landings an active entry can match are looked up: one query per
    // landing made a change with many landings quadratic (M-20).
    let active = queue::active_keys(db)?;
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
    // A landing that is exactly an entry's candidate settles that entry first;
    // only then may another landing of the same version claim what is left.
    let (exact, by_version): (Vec<_>, Vec<_>) = after_known
        .iter()
        .partition(|(mc, _)| active.candidates.contains(*mc));
    for (mc, row) in exact.into_iter().chain(by_version) {
        if retracted
            .0
            .get(mc.as_str())
            .is_some_and(|i| *i > retracted.1)
        {
            continue;
        }
        let key = (row.change_id.clone(), row.version.clone());
        if !active.candidates.contains(mc) && !active.lands.contains(&key) {
            continue;
        }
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
