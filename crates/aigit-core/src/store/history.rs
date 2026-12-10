//! Applying `trunk_step::eval_batch` plans to SQLite `trunk_landings`,
//! projecting legacy `landings`/`reverted`, settling active queue entries,
//! and emitting state-diff `landed`/`reverted` events and change reopens.
use super::db::rows;
use super::history_diff::{LiveMap, emit_state_diff};
use super::landings::{self, LiveSpell};
use super::trunk_step::{
    BatchPlan, BatchRevertSettle, PriorCommit, PriorTrunk, RevertSettleKind, eval_batch,
};
use super::{failpoint, now};
use crate::error::Result;
use crate::git::StepBatch;
use crate::message::{CommitKind, CommitTrailers};
use crate::names::opt_who;
use crate::queue::{self, LandMatch};
use rusqlite::{Connection, params};
use std::collections::{BTreeSet, HashMap, HashSet};

/// How `apply_reconcile` updates `trunk_landings` and computes before/after diffs.
pub(super) enum ReconcileMode {
    Incremental {
        fork_step: i64,
        undo: bool,
    },
    FullRebuild {
        before_from_legacy: bool,
        emit_events: bool,
        preserve_created: bool,
    },
}

/// Summary returned to `store/reconcile.rs` after applying batches inside a write tx.
pub(super) struct ApplyOutcome {
    pub(super) external: usize,
    pub(super) final_step: i64,
    pub(super) settled_ids: Vec<i64>,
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

    fn live_spell(&self, change: &str, version: &str) -> Result<Option<String>> {
        Ok(landings::live_version_spell(self.0, change, version)?.map(|s| s.main_commit))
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
    let (is_full, emit_events, preserve_created, start_step) = match mode {
        ReconcileMode::Incremental { fork_step, .. } => (false, true, false, fork_step),
        ReconcileMode::FullRebuild {
            emit_events,
            preserve_created,
            ..
        } => (true, emit_events, preserve_created, 0),
    };

    let before = capture_before(db, batches, &mode)?;
    let before_live = before.live_spells;
    let before_change_live = before.live_changes;
    let mut scope_versions = before.scope_versions;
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

    for (i, batch) in batches.iter().enumerate() {
        cur_step = start_step + (i as i64) + 1;
        let plan = eval_batch(&DbPriorTrunk(db), batch, cur_step, new_set.as_ref())?;
        external += plan.external;
        apply_plan_to_trunk(db, &plan, ts, &old_created)?;
        if !is_full {
            landings::project_batch_delta(db, &plan, ts)?;
        }
        for ins in &plan.inserts {
            insert_prev_main.insert(ins.main_commit.clone(), ins.prev_main.clone());
        }
        all_revert_settles.extend(plan.revert_settles);
        scope_versions.extend(plan.touched_versions);
        if i == 0 && batches.len() > 1 {
            failpoint("reconcile_mid_batch");
        }
    }

    if is_full {
        let rev_map = preserve_created.then_some(&old_rev_created);
        landings::project_full(db, rev_map)?;
    }

    let after_live = capture_after(db, is_full, &scope_versions)?;
    let (settled_ids, land_entries, rev_entries) =
        settle_queue(db, &after_live, &insert_prev_main, &all_revert_settles)?;

    if emit_events {
        emit_state_diff(
            db,
            &before_live,
            &before_change_live,
            &after_live,
            &land_entries,
            &rev_entries,
            new_main,
            cur_step,
        )?;
    }

    Ok(ApplyOutcome {
        external,
        final_step: cur_step,
        settled_ids,
    })
}

struct BeforeSnapshot {
    live_spells: LiveMap,
    live_changes: HashSet<String>,
    scope_versions: BTreeSet<(String, String)>,
}

fn capture_before(
    db: &Connection,
    batches: &[StepBatch],
    mode: &ReconcileMode,
) -> Result<BeforeSnapshot> {
    match mode {
        ReconcileMode::FullRebuild {
            before_from_legacy: true,
            ..
        } => {
            let live_spells = all_live_from_legacy(db)?;
            let live_changes: HashSet<String> =
                live_spells.keys().map(|(c, _)| c.clone()).collect();
            Ok(BeforeSnapshot {
                live_spells,
                live_changes,
                scope_versions: BTreeSet::new(),
            })
        }
        ReconcileMode::FullRebuild {
            before_from_legacy: false,
            ..
        } => {
            let live_spells = all_live_from_trunk(db)?;
            let live_changes: HashSet<String> =
                live_spells.keys().map(|(c, _)| c.clone()).collect();
            Ok(BeforeSnapshot {
                live_spells,
                live_changes,
                scope_versions: BTreeSet::new(),
            })
        }
        ReconcileMode::Incremental { fork_step, undo } => {
            let mut scope = collect_batch_versions(db, batches)?;
            if *undo {
                collect_undone_versions(db, *fork_step, &mut scope)?;
            }
            let mut live_spells = LiveMap::new();
            let mut live_changes = HashSet::new();
            let mut checked_changes = HashSet::new();
            for (ch, ver) in &scope {
                if let Some(sp) = landings::known_live_version_spell(db, ch, ver)? {
                    live_spells.insert((ch.clone(), ver.clone()), sp);
                }
                if checked_changes.insert(ch.as_str()) && landings::change_has_live_landing(db, ch)?
                {
                    live_changes.insert(ch.clone());
                }
            }
            Ok(BeforeSnapshot {
                live_spells,
                live_changes,
                scope_versions: scope,
            })
        }
    }
}

fn collect_batch_versions(
    db: &Connection,
    batches: &[StepBatch],
) -> Result<BTreeSet<(String, String)>> {
    let mut out = BTreeSet::new();
    for batch in batches {
        for c in &batch.commits {
            match CommitTrailers::parse(&c.message).into_kind() {
                CommitKind::Outside => {}
                CommitKind::Landing { change, version } => {
                    out.insert((change, version));
                }
                CommitKind::Revert { reverts } | CommitKind::Rollback { reverts, .. } => {
                    for t in reverts {
                        if let Some(info) = landings::commit_landing(db, &t)? {
                            out.insert((info.change_id, info.version));
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

fn collect_undone_versions(
    db: &Connection,
    fork_step: i64,
    out: &mut BTreeSet<(String, String)>,
) -> Result<()> {
    for sql in [
        "SELECT change_id, version FROM trunk_landings WHERE step_no>?1",
        "SELECT change_id, version FROM trunk_landings WHERE reverted_step>?1",
        "SELECT change_id, version FROM trunk_landings WHERE spell_reverted_step>?1",
    ] {
        for pair in rows::<(String, String)>(db, sql, [fork_step])? {
            out.insert(pair);
        }
    }
    Ok(())
}

fn all_live_from_trunk(db: &Connection) -> Result<LiveMap> {
    type Raw = (
        String,
        String,
        String,
        i64,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let sql = "SELECT tl.change_id, tl.version, tl.main_commit, tl.created,
                      tl.step_no, tl.batch_ord,
                      tl.name, tl.email, tl.machine, tl.machine_id, tl.agent
               FROM trunk_landings tl
               JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
               WHERE tl.spell_live=1 AND tl.spell_reverted_by IS NULL
               ORDER BY tl.step_no, tl.batch_ord";
    let mut out = LiveMap::new();
    for (ch, ver, mc, created, step_no, batch_ord, n, e, m, mid, a) in rows::<Raw>(db, sql, [])? {
        out.insert(
            (ch, ver),
            LiveSpell {
                main_commit: mc,
                created,
                step_no,
                batch_ord,
                who: opt_who((n, e, m, mid, a)),
            },
        );
    }
    Ok(out)
}

fn all_live_from_legacy(db: &Connection) -> Result<LiveMap> {
    type Raw = (
        String,
        String,
        String,
        i64,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let sql = "SELECT l.change_id, l.version, l.main_commit, l.created, l.rowid,
                      l.name, l.email, l.machine, l.machine_id, l.agent
               FROM landings l
               JOIN versions v ON v.commit_sha=l.version AND v.change_id=l.change_id
               LEFT JOIN reverted r ON r.landing=l.main_commit
               WHERE r.landing IS NULL
               ORDER BY l.rowid";
    let mut out = LiveMap::new();
    for (ch, ver, mc, created, rowid, n, e, m, mid, a) in rows::<Raw>(db, sql, [])? {
        out.insert(
            (ch, ver),
            LiveSpell {
                main_commit: mc,
                created,
                step_no: rowid,
                batch_ord: 0,
                who: opt_who((n, e, m, mid, a)),
            },
        );
    }
    Ok(out)
}

fn capture_after(
    db: &Connection,
    is_full: bool,
    scope: &BTreeSet<(String, String)>,
) -> Result<LiveMap> {
    if is_full {
        return all_live_from_trunk(db);
    }
    let mut out = LiveMap::new();
    for (ch, ver) in scope {
        if let Some(sp) = landings::known_live_version_spell(db, ch, ver)? {
            out.insert((ch.clone(), ver.clone()), sp);
        }
    }
    Ok(out)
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
        "UPDATE trunk_landings SET reverted_by=NULL, reverted_step=NULL WHERE reverted_step>?1",
    )?
    .execute([fork_step])?;
    db.prepare_cached(
        "UPDATE trunk_landings SET spell_reverted_by=NULL, spell_reverted_step=NULL
         WHERE spell_reverted_step>?1",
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
           reverted_by, reverted_step, spell_live, spell_reverted_by, spell_reverted_step,
           created, name, email, machine, machine_id, agent)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10, ?11, ?12, ?13, ?14, ?15)",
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
            i64::from(ins.spell_live),
            created,
            ins.who.name,
            ins.who.email,
            ins.who.machine,
            ins.who.machine_id,
            ins.who.agent,
        ])?;
    }
    let mut cr_stmt = db.prepare_cached(
        "UPDATE trunk_landings SET reverted_by=?2, reverted_step=?3
         WHERE main_commit=?1 AND reverted_by IS NULL",
    )?;
    for cr in &plan.prior_commit_reverts {
        cr_stmt.execute(params![cr.target, cr.reverted_by, cr.reverted_step])?;
    }
    let mut sr_stmt = db.prepare_cached(
        "UPDATE trunk_landings SET spell_reverted_by=?2, spell_reverted_step=?3
         WHERE main_commit=?1 AND spell_reverted_by IS NULL",
    )?;
    for sr in &plan.prior_spell_reverts {
        sr_stmt.execute(params![sr.spell_commit, sr.reverted_by, sr.reverted_step])?;
    }
    Ok(())
}

type SettleSummary = (
    Vec<i64>,
    HashMap<(String, String), i64>,
    HashMap<String, i64>,
);

fn settle_queue(
    db: &Connection,
    after_live: &LiveMap,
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
    for ((ch, ver), sp) in after_live {
        let prev = insert_prev_main
            .get(&sp.main_commit)
            .and_then(Option::as_deref);
        let (pref, ids) = queue::settle_landed(
            db,
            &sp.main_commit,
            prev,
            LandMatch::Land {
                change: ch,
                version: ver,
            },
        )?;
        if let Some(id) = pref {
            land_entries.insert((ch.clone(), ver.clone()), id);
        }
        settled_ids.extend(ids);
    }
    Ok((settled_ids, land_entries, rev_entries))
}
