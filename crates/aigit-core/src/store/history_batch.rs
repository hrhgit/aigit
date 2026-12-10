//! Multi-commit merge batch state machine (`liveVersionStep` in
//! `formal/AigitFormal/Multi/History.lean`) and pure history verification
//! simulator (`expected_main_tables`) for `verify_main_history`.
use super::db::row;
use super::history::{
    ReplayContext, has_version, insert_trunk_landing, live_pending_landing, live_version_landing,
    record_known_live_landing, record_known_version_revert,
};
use crate::error::Result;
use crate::git::{StepBatch, StepCommit};
use crate::message::{CommitKind, CommitTrailers};
use crate::names::{Who, from_commit};
use crate::queue::{self, LandMatch};
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};

struct BatchLand {
    idx: usize,
    commit: String,
    prev_main: Option<String>,
    who: Who,
}

struct BatchRev {
    idx: usize,
    commit: String,
    target: String,
    entry: Option<i64>,
}

enum VersionAction {
    Revert {
        idx: usize,
        change: String,
        version: String,
        rev_commit: String,
        target: String,
        entry: Option<i64>,
        allow_reopen: bool,
    },
    Land {
        idx: usize,
        change: String,
        version: String,
        commit: String,
        prev_main: Option<String>,
        who: Who,
    },
}

impl VersionAction {
    fn sort_key(&self) -> (usize, u8) {
        match self {
            VersionAction::Revert { idx, .. } => (*idx, 0),
            VersionAction::Land { idx, .. } => (*idx, 1),
        }
    }
}

/// Indices of every commit in `batch` that is a strict ancestor of `batch.commits[start]`.
fn in_batch_ancestors(
    batch: &StepBatch,
    by_id: &HashMap<&str, usize>,
    start: usize,
) -> HashSet<usize> {
    let mut anc = HashSet::new();
    let mut stack = vec![start];
    while let Some(u) = stack.pop() {
        for p in &batch.commits[u].parents {
            if let Some(&p_idx) = by_id.get(p.as_str())
                && anc.insert(p_idx)
            {
                stack.push(p_idx);
            }
        }
    }
    anc
}

fn find_net_live_landing<'a>(
    batch: &StepBatch,
    by_id: &HashMap<&str, usize>,
    lands: &'a [BatchLand],
    revs: &[BatchRev],
    anc_cache: &mut HashMap<usize, HashSet<usize>>,
) -> Option<&'a BatchLand> {
    lands.iter().find(|l| {
        !revs.iter().any(|r| {
            if r.target == l.commit {
                return true;
            }
            let anc = anc_cache
                .entry(r.idx)
                .or_insert_with(|| in_batch_ancestors(batch, by_id, r.idx));
            anc.contains(&l.idx)
        })
    })
}

struct BatchScan<'a> {
    by_id: HashMap<&'a str, usize>,
    parsed: Vec<CommitKind>,
    lands_by_ver: HashMap<(String, String), Vec<BatchLand>>,
    revs_by_ver: HashMap<(String, String), Vec<BatchRev>>,
    touched_order: Vec<(String, String)>,
    touched_set: HashSet<(String, String)>,
}

impl<'a> BatchScan<'a> {
    fn touch(&mut self, ch: &str, ver: &str) {
        let key = (ch.to_string(), ver.to_string());
        if self.touched_set.insert(key.clone()) {
            self.touched_order.push(key);
        }
    }
}

fn scan_batch_landings<'a>(db: &Connection, batch: &'a StepBatch) -> Result<BatchScan<'a>> {
    let mut scan = BatchScan {
        by_id: HashMap::with_capacity(batch.commits.len()),
        parsed: Vec::with_capacity(batch.commits.len()),
        lands_by_ver: HashMap::new(),
        revs_by_ver: HashMap::new(),
        touched_order: Vec::new(),
        touched_set: HashSet::new(),
    };
    for (idx, c) in batch.commits.iter().enumerate() {
        scan.by_id.insert(c.id.as_str(), idx);
        let kind = CommitTrailers::parse(&c.message).into_kind();
        if let CommitKind::Landing { change, version } = &kind {
            let who = from_commit(&c.author, &c.message);
            insert_trunk_landing(db, &c.id, change, version, &who)?;
            scan.touch(change, version);
            scan.lands_by_ver
                .entry((change.clone(), version.clone()))
                .or_default()
                .push(BatchLand {
                    idx,
                    commit: c.id.clone(),
                    prev_main: c.parents.first().cloned(),
                    who,
                });
        }
        scan.parsed.push(kind);
    }
    Ok(scan)
}

#[allow(clippy::too_many_arguments)]
fn record_batch_revert_target(
    db: &Connection,
    idx: usize,
    c: &StepCommit,
    prev_main: Option<&str>,
    target: &str,
    rb_entry: Option<i64>,
    is_rollback: bool,
    scan: &mut BatchScan<'_>,
) -> Result<bool> {
    let found = row::<(String, String, Option<String>)>(
        db,
        "SELECT change_id, version, reverted_by FROM trunk_landings WHERE main_commit=?1",
        [target],
    )?;
    let Some((change, version, prev_rev_by)) = found else {
        return Ok(false);
    };
    let in_batch = scan.by_id.contains_key(target);
    let newly_reverted = prev_rev_by.is_none();
    if !newly_reverted && !in_batch {
        // Target landing from an earlier batch was already reverted before:
        // a second revert naming the same commit takes nothing more back.
        return Ok(false);
    }
    if newly_reverted {
        db.prepare_cached(
            "UPDATE trunk_landings SET reverted_by=?2 WHERE main_commit=?1 AND reverted_by IS NULL",
        )?
        .execute([target, c.id.as_str()])?;
    }
    let entry = if is_rollback {
        rb_entry
    } else if newly_reverted {
        queue::settle_landed(db, &c.id, prev_main, LandMatch::Revert { landing: target })?
    } else {
        None
    };
    scan.touch(&change, &version);
    scan.revs_by_ver
        .entry((change.clone(), version.clone()))
        .or_default()
        .push(BatchRev {
            idx,
            commit: c.id.clone(),
            target: target.to_string(),
            entry,
        });
    Ok(newly_reverted && has_version(db, &change, &version)?)
}

fn scan_batch_reverts(
    db: &Connection,
    batch: &StepBatch,
    ctx: &ReplayContext,
    scan: &mut BatchScan<'_>,
) -> Result<usize> {
    let parsed = std::mem::take(&mut scan.parsed);
    let mut external = 0usize;
    for (idx, (c, kind)) in batch.commits.iter().zip(parsed).enumerate() {
        let prev_main = c.parents.first().map(String::as_str);
        let is_ext = match kind {
            CommitKind::Outside => true,
            CommitKind::Landing { change, version } => !has_version(db, &change, &version)?,
            CommitKind::Rollback {
                target,
                upto,
                reverts,
            } => {
                let rb_entry = match (target.as_deref(), upto.as_deref()) {
                    (Some(target), Some(upto)) => queue::settle_landed(
                        db,
                        &c.id,
                        prev_main,
                        LandMatch::Rollback { target, upto },
                    )?,
                    _ => None,
                };
                for t in reverts {
                    record_batch_revert_target(db, idx, c, prev_main, &t, rb_entry, true, scan)?;
                }
                false
            }
            CommitKind::Revert { reverts } => {
                let mut any = false;
                for t in reverts {
                    any |=
                        record_batch_revert_target(db, idx, c, prev_main, &t, None, false, scan)?;
                }
                !any
            }
        };
        if is_ext && ctx.is_new_commit(&c.id) {
            external += 1;
        }
    }
    Ok(external)
}

fn plan_batch_actions(
    db: &Connection,
    batch: &StepBatch,
    scan: &mut BatchScan<'_>,
) -> Result<Vec<VersionAction>> {
    let mut anc_cache: HashMap<usize, HashSet<usize>> = HashMap::new();
    let mut actions = Vec::new();
    for (ch, ver) in std::mem::take(&mut scan.touched_order) {
        let key = (ch.clone(), ver.clone());
        let lands = scan.lands_by_ver.remove(&key).unwrap_or_default();
        let revs = scan.revs_by_ver.remove(&key).unwrap_or_default();
        let net_live = find_net_live_landing(batch, &scan.by_id, &lands, &revs, &mut anc_cache);
        let prev_rev = revs
            .iter()
            .find(|r| !scan.by_id.contains_key(r.target.as_str()));
        let cur_live = if has_version(db, &ch, &ver)? {
            live_version_landing(db, &ch, &ver)?
        } else {
            live_pending_landing(db, &ch, &ver)?
        };
        if cur_live.is_some()
            && let Some(rev) = prev_rev
        {
            actions.push(VersionAction::Revert {
                idx: rev.idx,
                change: ch.clone(),
                version: ver.clone(),
                rev_commit: rev.commit.clone(),
                target: rev.target.clone(),
                entry: rev.entry,
                allow_reopen: net_live.is_none(),
            });
            if let Some(land) = net_live {
                actions.push(VersionAction::Land {
                    idx: land.idx,
                    change: ch,
                    version: ver,
                    commit: land.commit.clone(),
                    prev_main: land.prev_main.clone(),
                    who: land.who.clone(),
                });
            }
        } else if cur_live.is_none()
            && let Some(land) = net_live
        {
            actions.push(VersionAction::Land {
                idx: land.idx,
                change: ch,
                version: ver,
                commit: land.commit.clone(),
                prev_main: land.prev_main.clone(),
                who: land.who.clone(),
            });
        }
    }
    actions.sort_by_key(VersionAction::sort_key);
    Ok(actions)
}

fn execute_batch_actions(
    db: &Connection,
    actions: Vec<VersionAction>,
    ctx: &ReplayContext,
    survives: &dyn Fn(&str, &str) -> bool,
) -> Result<()> {
    for action in actions {
        match action {
            VersionAction::Revert {
                change,
                version,
                rev_commit,
                target,
                entry,
                allow_reopen,
                ..
            } => {
                if has_version(db, &change, &version)? {
                    if let Some(live_l) = live_version_landing(db, &change, &version)? {
                        record_known_version_revert(
                            db,
                            &live_l,
                            &target,
                            &rev_commit,
                            &change,
                            &version,
                            entry,
                            allow_reopen,
                            ctx,
                        )?;
                    }
                } else if let Some(live_p) = live_pending_landing(db, &change, &version)? {
                    db.prepare_cached(
                        "UPDATE trunk_landings SET pending_reverted_by=?2 WHERE main_commit=?1",
                    )?
                    .execute([live_p.as_str(), rev_commit.as_str()])?;
                }
            }
            VersionAction::Land {
                change,
                version,
                commit,
                prev_main,
                who,
                ..
            } => {
                if has_version(db, &change, &version)? {
                    record_known_live_landing(
                        db,
                        &commit,
                        prev_main.as_deref(),
                        &change,
                        &version,
                        &who,
                        ctx,
                        survives(&change, &version),
                    )?;
                } else {
                    db.prepare_cached("UPDATE trunk_landings SET pending=1 WHERE main_commit=?1")?
                        .execute([&commit])?;
                }
            }
        }
    }
    Ok(())
}

/// Multi-commit first-parent merge batch: implements `liveVersionStep` from
/// `formal/AigitFormal/Multi/History.lean` across all commits in `prev..tip`.
pub(super) fn apply_multi_commit_batch(
    db: &Connection,
    batch: &StepBatch,
    ctx: &ReplayContext,
    survives: &dyn Fn(&str, &str) -> bool,
) -> Result<usize> {
    let mut scan = scan_batch_landings(db, batch)?;
    let external = scan_batch_reverts(db, batch, ctx, &mut scan)?;
    let actions = plan_batch_actions(db, batch, &mut scan)?;
    execute_batch_actions(db, actions, ctx, survives)?;
    Ok(external)
}

#[derive(Default)]
struct VerifyState {
    trunk_map: HashMap<String, (String, String)>,
    reverted_targets: HashSet<String>,
    live_by_ver: HashMap<(String, String), String>,
    exp_landings: BTreeMap<String, (String, String)>,
    exp_reverted: BTreeMap<String, String>,
}

type SimRevsMap = HashMap<(String, String), Vec<(usize, String, String)>>;

fn simulate_batch(st: &mut VerifyState, batch: &StepBatch, versions: &HashSet<(String, String)>) {
    let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(batch.commits.len());
    let mut lands_by_ver: HashMap<(String, String), Vec<(usize, String)>> = HashMap::new();
    let mut revs_by_ver: SimRevsMap = HashMap::new();
    let mut touched: Vec<(String, String)> = Vec::new();
    let mut touched_set: HashSet<(String, String)> = HashSet::new();
    let mut parsed = Vec::with_capacity(batch.commits.len());

    for (idx, c) in batch.commits.iter().enumerate() {
        by_id.insert(c.id.as_str(), idx);
        let kind = CommitTrailers::parse(&c.message).into_kind();
        if let CommitKind::Landing { change, version } = &kind {
            let key = (change.clone(), version.clone());
            st.trunk_map
                .entry(c.id.clone())
                .or_insert_with(|| key.clone());
            if touched_set.insert(key.clone()) {
                touched.push(key.clone());
            }
            lands_by_ver
                .entry(key)
                .or_default()
                .push((idx, c.id.clone()));
        }
        parsed.push(kind);
    }
    for (idx, (c, kind)) in batch.commits.iter().zip(parsed).enumerate() {
        let reverts = match kind {
            CommitKind::Revert { reverts } | CommitKind::Rollback { reverts, .. } => reverts,
            _ => continue,
        };
        for target in reverts {
            let Some(key) = st.trunk_map.get(&target).cloned() else {
                continue;
            };
            let in_batch = by_id.contains_key(target.as_str());
            let newly = st.reverted_targets.insert(target.clone());
            if !newly && !in_batch {
                continue;
            }
            if touched_set.insert(key.clone()) {
                touched.push(key.clone());
            }
            revs_by_ver
                .entry(key)
                .or_default()
                .push((idx, c.id.clone(), target));
        }
    }
    let mut anc_cache: HashMap<usize, HashSet<usize>> = HashMap::new();
    for key in touched {
        if !versions.contains(&(key.1.clone(), key.0.clone())) {
            continue;
        }
        let lands = lands_by_ver.remove(&key).unwrap_or_default();
        let revs = revs_by_ver.remove(&key).unwrap_or_default();
        let net_live = lands.iter().find(|(l_idx, l_id)| {
            !revs.iter().any(|(r_idx, _, target)| {
                if target == l_id {
                    return true;
                }
                let anc = anc_cache
                    .entry(*r_idx)
                    .or_insert_with(|| in_batch_ancestors(batch, &by_id, *r_idx));
                anc.contains(l_idx)
            })
        });
        let prev_rev = revs
            .iter()
            .find(|(_, _, t)| !by_id.contains_key(t.as_str()));
        if let Some(live_l) = st.live_by_ver.get(&key).cloned() {
            if let Some((_, rev_c, _)) = prev_rev {
                st.exp_reverted
                    .entry(live_l)
                    .or_insert_with(|| rev_c.clone());
                st.live_by_ver.remove(&key);
                if let Some((_, land_c)) = net_live {
                    st.exp_landings.insert(land_c.clone(), key.clone());
                    st.live_by_ver.insert(key, land_c.clone());
                }
            }
        } else if let Some((_, land_c)) = net_live {
            st.exp_landings.insert(land_c.clone(), key.clone());
            st.live_by_ver.insert(key, land_c.clone());
        }
    }
}

/// Pure simulation of the exact same `StepBatch` rules for `verify_main_history`
/// (checks `landings` and `reverted` against reachable git history without mutating DB).
pub(super) fn expected_main_tables(
    batches: &[StepBatch],
    versions: &HashSet<(String, String)>,
) -> (BTreeMap<String, (String, String)>, BTreeMap<String, String>) {
    let mut st = VerifyState::default();
    for batch in batches {
        simulate_batch(&mut st, batch, versions);
    }
    (st.exp_landings, st.exp_reverted)
}
