//! Pure, order-independent first-parent step state machine for trunk landings
//! and reverts, matching `formal/AigitFormal/Multi/History.lean::liveVersionStep`.
//!
//! This is the sole definition of landing/revert recognition in the kernel:
//! both incremental reconciliation (`store/history.rs`) and full verification
//! (`store/reconcile.rs`) execute `eval_batch`.
use crate::error::Result;
use crate::git::StepBatch;
use crate::message::{CommitKind, CommitTrailers};
use crate::names::{Who, from_commit};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Commit-level state of a previously recorded landing in `trunk_landings`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PriorCommit {
    pub change_id: String,
    pub version: String,
    pub reverted_by: Option<String>,
}

/// Read-only view of trunk state frozen at the start of a batch.
pub(crate) trait PriorTrunk {
    fn commit_info(&self, commit: &str) -> Result<Option<PriorCommit>>;
    fn live_spell(&self, change: &str, version: &str) -> Result<Option<String>>;
    fn has_version(&self, change: &str, version: &str) -> Result<bool>;
}

/// One landing commit inserted into `trunk_landings` by a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BatchInsert {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub step_no: i64,
    pub batch_ord: i64,
    pub on_first_parent: bool,
    pub reverted_by: Option<String>,
    pub reverted_step: Option<i64>,
    pub spell_live: bool,
    pub who: Who,
    pub prev_main: Option<String>,
}

/// Commit-level `reverted_by` update for a landing from an earlier batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PriorCommitRevert {
    pub target: String,
    pub reverted_by: String,
    pub reverted_step: i64,
}

/// Version-spell `spell_reverted_by` update ending an earlier live spell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PriorSpellRevert {
    pub spell_commit: String,
    pub reverted_by: String,
    pub reverted_step: i64,
}

/// Queue-settling record for a valid revert or rollback commit in a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RevertSettleKind {
    Revert(Vec<String>),
    Rollback { target: String, upto: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BatchRevertSettle {
    pub commit: String,
    pub prev_main: Option<String>,
    pub kind: RevertSettleKind,
}

/// Complete state transition produced by `eval_batch` for one first-parent step.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BatchPlan {
    pub inserts: Vec<BatchInsert>,
    pub prior_commit_reverts: Vec<PriorCommitRevert>,
    pub prior_spell_reverts: Vec<PriorSpellRevert>,
    pub revert_settles: Vec<BatchRevertSettle>,
    pub external: usize,
    pub touched_versions: BTreeSet<(String, String)>,
}

struct ParsedBatch<'a> {
    by_id: HashMap<&'a str, usize>,
    kinds: Vec<CommitKind>,
    /// Deterministic parent-order-independent rank for each commit index.
    ord_of: Vec<i64>,
    /// In-batch landings keyed by commit SHA -> `(change, version, commit_idx)`.
    landings: HashMap<&'a str, (String, String, usize)>,
}

/// Assign a deterministic, parent-order-independent topological rank to each
/// commit in `batch`: every in-batch parent gets a smaller rank than its child,
/// and incomparable commits tie-break by commit SHA.
fn kahn_topo_ranks(batch: &StepBatch, by_id: &HashMap<&str, usize>) -> Vec<i64> {
    let n = batch.commits.len();
    if n <= 1 {
        return vec![0; n];
    }
    let mut in_deg = vec![0usize; n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (idx, c) in batch.commits.iter().enumerate() {
        let mut seen_p = HashSet::new();
        for p in &c.parents {
            if let Some(&p_idx) = by_id.get(p.as_str())
                && seen_p.insert(p_idx)
            {
                children[p_idx].push(idx);
                in_deg[idx] += 1;
            }
        }
    }
    let mut ready: BTreeSet<(&str, usize)> = BTreeSet::new();
    for (idx, &deg) in in_deg.iter().enumerate() {
        if deg == 0 {
            ready.insert((batch.commits[idx].id.as_str(), idx));
        }
    }
    let mut ord_of = vec![0i64; n];
    let mut next_ord = 0i64;
    while let Some((_, idx)) = ready.pop_first() {
        ord_of[idx] = next_ord;
        next_ord += 1;
        for &child in &children[idx] {
            in_deg[child] -= 1;
            if in_deg[child] == 0 {
                ready.insert((batch.commits[child].id.as_str(), child));
            }
        }
    }
    for (idx, &deg) in in_deg.iter().enumerate() {
        if deg > 0 {
            ord_of[idx] = next_ord;
            next_ord += 1;
        }
    }
    ord_of
}

fn parse_batch(batch: &StepBatch) -> ParsedBatch<'_> {
    let mut by_id = HashMap::with_capacity(batch.commits.len());
    for (idx, c) in batch.commits.iter().enumerate() {
        by_id.insert(c.id.as_str(), idx);
    }
    let ord_of = kahn_topo_ranks(batch, &by_id);
    let mut kinds = Vec::with_capacity(batch.commits.len());
    let mut landings = HashMap::new();
    for (idx, c) in batch.commits.iter().enumerate() {
        let kind = CommitTrailers::parse(&c.message).into_kind();
        if let CommitKind::Landing { change, version } = &kind {
            landings.insert(c.id.as_str(), (change.clone(), version.clone(), idx));
        }
        kinds.push(kind);
    }
    ParsedBatch {
        by_id,
        kinds,
        ord_of,
        landings,
    }
}

/// Cached set of all in-batch ancestors of commit `idx` (including `idx` itself).
fn in_batch_ancestors<'a>(
    batch: &StepBatch,
    by_id: &HashMap<&str, usize>,
    idx: usize,
    cache: &'a mut HashMap<usize, HashSet<usize>>,
) -> &'a HashSet<usize> {
    cache.entry(idx).or_insert_with(|| {
        let mut seen = HashSet::new();
        let mut stack = vec![idx];
        seen.insert(idx);
        while let Some(cur) = stack.pop() {
            for p in &batch.commits[cur].parents {
                if let Some(&p_idx) = by_id.get(p.as_str())
                    && seen.insert(p_idx)
                {
                    stack.push(p_idx);
                }
            }
        }
        seen
    })
}

/// Pick one deterministic representative from `candidates` independent of merge
/// parent order: DAG-minimal commits first (no other candidate is a strict
/// ancestor), tie-breaking by lexicographically smallest commit SHA.
fn pick_min_in_dag(
    batch: &StepBatch,
    by_id: &HashMap<&str, usize>,
    candidates: &[usize],
    anc_cache: &mut HashMap<usize, HashSet<usize>>,
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    if candidates.len() == 1 {
        return Some(candidates[0]);
    }
    let uniq: BTreeSet<usize> = candidates.iter().copied().collect();
    let mut minimal = Vec::new();
    for &c in &uniq {
        let ancs = in_batch_ancestors(batch, by_id, c, anc_cache);
        let has_earlier = uniq
            .iter()
            .any(|&other| other != c && ancs.contains(&other));
        if !has_earlier {
            minimal.push(c);
        }
    }
    minimal
        .into_iter()
        .min_by(|&a, &b| batch.commits[a].id.cmp(&batch.commits[b].id))
}

#[derive(Clone, Debug)]
struct ValidRevEdge {
    rev_idx: usize,
    target: String,
    is_in_batch: bool,
}

#[derive(Default)]
struct BatchAccum {
    ver_lands: BTreeMap<(String, String), Vec<usize>>,
    ver_revs: BTreeMap<(String, String), Vec<ValidRevEdge>>,
    in_batch_rev_by: HashMap<usize, Vec<usize>>,
    prior_rev_by: BTreeMap<String, Vec<usize>>,
}

fn classify_batch_commits(
    prior: &impl PriorTrunk,
    batch: &StepBatch,
    parsed: &ParsedBatch<'_>,
    new_commits: Option<&HashSet<&str>>,
    plan: &mut BatchPlan,
) -> Result<BatchAccum> {
    let mut acc = BatchAccum::default();
    let is_new = |id: &str| new_commits.is_none_or(|set| set.contains(id));
    for (idx, c) in batch.commits.iter().enumerate() {
        let prev_main = c.parents.first().cloned();
        match &parsed.kinds[idx] {
            CommitKind::Outside => {
                if is_new(&c.id) {
                    plan.external += 1;
                }
            }
            CommitKind::Landing { change, version } => {
                acc.ver_lands
                    .entry((change.clone(), version.clone()))
                    .or_default()
                    .push(idx);
                plan.touched_versions
                    .insert((change.clone(), version.clone()));
                if is_new(&c.id) && !prior.has_version(change, version)? {
                    plan.external += 1;
                }
            }
            CommitKind::Rollback {
                target,
                upto,
                reverts,
            } => {
                let _ = collect_valid_reverts(
                    prior,
                    parsed,
                    idx,
                    reverts,
                    &mut acc.ver_revs,
                    &mut acc.in_batch_rev_by,
                    &mut acc.prior_rev_by,
                    &mut plan.touched_versions,
                )?;
                if let (Some(target), Some(upto)) = (target.clone(), upto.clone()) {
                    plan.revert_settles.push(BatchRevertSettle {
                        commit: c.id.clone(),
                        prev_main,
                        kind: RevertSettleKind::Rollback { target, upto },
                    });
                }
            }
            CommitKind::Revert { reverts } => {
                let (valid_targets, any_known) = collect_valid_reverts(
                    prior,
                    parsed,
                    idx,
                    reverts,
                    &mut acc.ver_revs,
                    &mut acc.in_batch_rev_by,
                    &mut acc.prior_rev_by,
                    &mut plan.touched_versions,
                )?;
                if !valid_targets.is_empty() {
                    plan.revert_settles.push(BatchRevertSettle {
                        commit: c.id.clone(),
                        prev_main,
                        kind: RevertSettleKind::Revert(valid_targets),
                    });
                }
                if is_new(&c.id) && !any_known {
                    plan.external += 1;
                }
            }
        }
    }
    Ok(acc)
}

/// Evaluate one first-parent step purely from `prior` (frozen at batch start)
/// and `batch`. When `new_commits` is `Some`, only commits in that set count
/// toward `external`.
pub(crate) fn eval_batch(
    prior: &impl PriorTrunk,
    batch: &StepBatch,
    step_no: i64,
    new_commits: Option<&HashSet<&str>>,
) -> Result<BatchPlan> {
    let parsed = parse_batch(batch);
    let mut plan = BatchPlan::default();
    let mut anc_cache: HashMap<usize, HashSet<usize>> = HashMap::new();
    let acc = classify_batch_commits(prior, batch, &parsed, new_commits, &mut plan)?;

    // Commit-level `reverted_by` for prior-batch targets.
    for (target, rev_idxs) in acc.prior_rev_by {
        if let Some(best) = pick_min_in_dag(batch, &parsed.by_id, &rev_idxs, &mut anc_cache) {
            plan.prior_commit_reverts.push(PriorCommitRevert {
                target,
                reverted_by: batch.commits[best].id.clone(),
                reverted_step: step_no,
            });
        }
    }

    let spell_winners = resolve_spells(
        prior,
        batch,
        &parsed,
        step_no,
        &plan.touched_versions,
        &acc.ver_lands,
        &acc.ver_revs,
        &mut anc_cache,
        &mut plan.prior_spell_reverts,
    )?;
    plan.inserts = build_inserts(
        batch,
        &parsed,
        step_no,
        &acc.in_batch_rev_by,
        &spell_winners,
        &mut anc_cache,
    );
    Ok(plan)
}

#[allow(clippy::too_many_arguments)]
fn resolve_spells(
    prior: &impl PriorTrunk,
    batch: &StepBatch,
    parsed: &ParsedBatch<'_>,
    step_no: i64,
    touched: &BTreeSet<(String, String)>,
    ver_lands: &BTreeMap<(String, String), Vec<usize>>,
    ver_revs: &BTreeMap<(String, String), Vec<ValidRevEdge>>,
    anc_cache: &mut HashMap<usize, HashSet<usize>>,
    prior_spell_reverts: &mut Vec<PriorSpellRevert>,
) -> Result<HashSet<usize>> {
    let mut spell_winners: HashSet<usize> = HashSet::new();
    for key in touched {
        let lands = ver_lands.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let revs = ver_revs.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let net_live = find_net_live(batch, &parsed.by_id, lands, revs, anc_cache);
        let prior_rev_idxs: Vec<usize> = revs
            .iter()
            .filter(|e| !e.is_in_batch)
            .map(|e| e.rev_idx)
            .collect();
        let prior_rev = pick_min_in_dag(batch, &parsed.by_id, &prior_rev_idxs, anc_cache);
        let prior_spell = prior.live_spell(&key.0, &key.1)?;

        match (prior_spell, prior_rev, net_live) {
            (Some(old_spell), Some(r_idx), None) => {
                prior_spell_reverts.push(PriorSpellRevert {
                    spell_commit: old_spell,
                    reverted_by: batch.commits[r_idx].id.clone(),
                    reverted_step: step_no,
                });
            }
            (Some(old_spell), Some(r_idx), Some(l_idx)) => {
                prior_spell_reverts.push(PriorSpellRevert {
                    spell_commit: old_spell,
                    reverted_by: batch.commits[r_idx].id.clone(),
                    reverted_step: step_no,
                });
                spell_winners.insert(l_idx);
            }
            (None, _, Some(l_idx)) => {
                spell_winners.insert(l_idx);
            }
            _ => {}
        }
    }
    Ok(spell_winners)
}

fn build_inserts(
    batch: &StepBatch,
    parsed: &ParsedBatch<'_>,
    step_no: i64,
    in_batch_rev_by: &HashMap<usize, Vec<usize>>,
    spell_winners: &HashSet<usize>,
    anc_cache: &mut HashMap<usize, HashSet<usize>>,
) -> Vec<BatchInsert> {
    let mut inserts = Vec::new();
    for (idx, c) in batch.commits.iter().enumerate() {
        let CommitKind::Landing { change, version } = &parsed.kinds[idx] else {
            continue;
        };
        let rev_by = in_batch_rev_by
            .get(&idx)
            .and_then(|rs| pick_min_in_dag(batch, &parsed.by_id, rs, anc_cache))
            .map(|r_idx| batch.commits[r_idx].id.clone());
        let reverted_step = rev_by.as_ref().map(|_| step_no);
        inserts.push(BatchInsert {
            main_commit: c.id.clone(),
            change_id: change.clone(),
            version: version.clone(),
            step_no,
            batch_ord: parsed.ord_of[idx],
            on_first_parent: c.id == batch.tip_id,
            reverted_by: rev_by,
            reverted_step,
            spell_live: spell_winners.contains(&idx),
            who: from_commit(&c.author, &c.message),
            prev_main: c.parents.first().cloned(),
        });
    }
    inserts.sort_by_key(|ins| ins.batch_ord);
    inserts
}

#[allow(clippy::too_many_arguments)]
fn collect_valid_reverts(
    prior: &impl PriorTrunk,
    parsed: &ParsedBatch<'_>,
    rev_idx: usize,
    reverts: &[String],
    ver_revs: &mut BTreeMap<(String, String), Vec<ValidRevEdge>>,
    in_batch_rev_by: &mut HashMap<usize, Vec<usize>>,
    prior_rev_by: &mut BTreeMap<String, Vec<usize>>,
    touched: &mut BTreeSet<(String, String)>,
) -> Result<(Vec<String>, bool)> {
    let mut valid_targets = Vec::new();
    let mut seen_target = HashSet::new();
    let mut any_known = false;
    for t in reverts {
        if !seen_target.insert(t.as_str()) {
            continue;
        }
        if let Some((ch, ver, l_idx)) = parsed.landings.get(t.as_str()) {
            in_batch_rev_by.entry(*l_idx).or_default().push(rev_idx);
            ver_revs
                .entry((ch.clone(), ver.clone()))
                .or_default()
                .push(ValidRevEdge {
                    rev_idx,
                    target: t.clone(),
                    is_in_batch: true,
                });
            touched.insert((ch.clone(), ver.clone()));
            valid_targets.push(t.clone());
            if prior.has_version(ch, ver)? {
                any_known = true;
            }
        } else if let Some(info) = prior.commit_info(t)?
            && info.reverted_by.is_none()
        {
            prior_rev_by.entry(t.clone()).or_default().push(rev_idx);
            ver_revs
                .entry((info.change_id.clone(), info.version.clone()))
                .or_default()
                .push(ValidRevEdge {
                    rev_idx,
                    target: t.clone(),
                    is_in_batch: false,
                });
            touched.insert((info.change_id.clone(), info.version.clone()));
            valid_targets.push(t.clone());
            if prior.has_version(&info.change_id, &info.version)? {
                any_known = true;
            }
        }
    }
    Ok((valid_targets, any_known))
}

fn find_net_live(
    batch: &StepBatch,
    by_id: &HashMap<&str, usize>,
    lands: &[usize],
    revs: &[ValidRevEdge],
    anc_cache: &mut HashMap<usize, HashSet<usize>>,
) -> Option<usize> {
    let mut surviving = Vec::new();
    for &l_idx in lands {
        let l_id = batch.commits[l_idx].id.as_str();
        let canceled = revs.iter().any(|edge| {
            edge.target == l_id
                || in_batch_ancestors(batch, by_id, edge.rev_idx, anc_cache).contains(&l_idx)
        });
        if !canceled {
            surviving.push(l_idx);
        }
    }
    pick_min_in_dag(batch, by_id, &surviving, anc_cache)
}

pub(crate) use super::trunk_state::TrunkState;

#[cfg(test)]
#[path = "trunk_step_tests.rs"]
mod tests;
