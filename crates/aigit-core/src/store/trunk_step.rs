//! Pure, parent-order-independent first-parent step state machine for
//! commit-level trunk landings and reverts.
//!
//! This is the sole definition of landing/revert recognition in the kernel:
//! both incremental reconciliation and full rebuild execute `eval_batch`.
use crate::error::Result;
use crate::git::StepBatch;
use crate::message::CommitKind;
#[cfg(test)]
use crate::message::CommitTrailers;
use crate::names::{Who, from_commit};
use serde::{Deserialize, Serialize};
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
    fn has_version(&self, change: &str, version: &str) -> Result<bool>;
}

/// One landing commit inserted into `trunk_landings` by a batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BatchInsert {
    pub main_commit: String,
    pub change_id: String,
    pub version: String,
    pub step_no: i64,
    pub batch_ord: i64,
    pub on_first_parent: bool,
    pub reverted_by: Option<String>,
    pub reverted_step: Option<i64>,
    pub reverted_ord: Option<i64>,
    pub who: Who,
    pub prev_main: Option<String>,
}

/// Commit-level `reverted_by` update for a landing from an earlier batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PriorCommitRevert {
    pub target: String,
    pub reverted_by: String,
    pub reverted_step: i64,
    pub reverted_ord: i64,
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
    pub revert_settles: Vec<BatchRevertSettle>,
    pub external: usize,
    pub touched_commits: BTreeSet<String>,
}

/// Parse every commit in `batch` once into its classified [`CommitKind`].
#[cfg(test)]
fn parse_batch_kinds(batch: &StepBatch) -> Vec<CommitKind> {
    batch
        .commits
        .iter()
        .map(|c| CommitTrailers::parse(&c.message).into_kind())
        .collect()
}

struct ParsedBatch<'a> {
    by_id: HashMap<&'a str, usize>,
    /// Deterministic parent-order-independent rank for each commit index.
    ord_of: Vec<i64>,
    /// In-batch landings keyed by commit SHA -> commit index.
    landings: HashMap<&'a str, usize>,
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

fn prepare_parsed<'a>(batch: &'a StepBatch, kinds: &'a [CommitKind]) -> ParsedBatch<'a> {
    let mut by_id = HashMap::with_capacity(batch.commits.len());
    let mut landings = HashMap::new();
    for (idx, c) in batch.commits.iter().enumerate() {
        by_id.insert(c.id.as_str(), idx);
        if matches!(kinds[idx], CommitKind::Landing { .. }) {
            landings.insert(c.id.as_str(), idx);
        }
    }
    let ord_of = kahn_topo_ranks(batch, &by_id);
    ParsedBatch {
        by_id,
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

fn collect_valid_reverts(
    prior: &impl PriorTrunk,
    parsed: &ParsedBatch<'_>,
    rev_idx: usize,
    reverts: &[String],
    in_batch_rev_by: &mut HashMap<usize, Vec<usize>>,
    prior_rev_by: &mut BTreeMap<String, Vec<usize>>,
    touched: &mut BTreeSet<String>,
) -> Result<Vec<String>> {
    let mut valid_targets = Vec::new();
    let mut seen_target = HashSet::new();
    for t in reverts {
        if !seen_target.insert(t.as_str()) {
            continue;
        }
        if let Some(&l_idx) = parsed.landings.get(t.as_str()) {
            in_batch_rev_by.entry(l_idx).or_default().push(rev_idx);
            touched.insert(t.clone());
            valid_targets.push(t.clone());
        } else if let Some(info) = prior.commit_info(t)?
            && info.reverted_by.is_none()
        {
            prior_rev_by.entry(t.clone()).or_default().push(rev_idx);
            touched.insert(t.clone());
            valid_targets.push(t.clone());
        }
    }
    Ok(valid_targets)
}

/// Evaluate one first-parent step purely from `prior` (frozen at batch start),
/// `batch`, and pre-parsed `kinds`. When `new_commits` is `Some`, only commits
/// in that set count toward `external`.
pub(crate) fn eval_batch_parsed(
    prior: &impl PriorTrunk,
    batch: &StepBatch,
    kinds: &[CommitKind],
    step_no: i64,
    new_commits: Option<&HashSet<&str>>,
) -> Result<BatchPlan> {
    debug_assert_eq!(batch.commits.len(), kinds.len());
    let parsed = prepare_parsed(batch, kinds);
    let mut plan = BatchPlan::default();
    let mut in_batch_rev_by: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut prior_rev_by: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let is_new = |id: &str| new_commits.is_none_or(|set| set.contains(id));

    for (idx, c) in batch.commits.iter().enumerate() {
        let prev_main = c.parents.first().cloned();
        match &kinds[idx] {
            CommitKind::Outside => {
                if is_new(&c.id) {
                    plan.external += 1;
                }
            }
            CommitKind::Landing { change, version } => {
                plan.touched_commits.insert(c.id.clone());
                if is_new(&c.id) && !prior.has_version(change, version)? {
                    plan.external += 1;
                }
            }
            CommitKind::Rollback {
                target,
                upto,
                reverts,
                ..
            } => {
                let _ = collect_valid_reverts(
                    prior,
                    &parsed,
                    idx,
                    reverts,
                    &mut in_batch_rev_by,
                    &mut prior_rev_by,
                    &mut plan.touched_commits,
                )?;
                if let (Some(target), Some(upto)) = (target.clone(), upto.clone()) {
                    plan.revert_settles.push(BatchRevertSettle {
                        commit: c.id.clone(),
                        prev_main,
                        kind: RevertSettleKind::Rollback { target, upto },
                    });
                }
            }
            CommitKind::Revert { reverts, .. } => {
                let valid_targets = collect_valid_reverts(
                    prior,
                    &parsed,
                    idx,
                    reverts,
                    &mut in_batch_rev_by,
                    &mut prior_rev_by,
                    &mut plan.touched_commits,
                )?;
                if !valid_targets.is_empty() {
                    plan.revert_settles.push(BatchRevertSettle {
                        commit: c.id.clone(),
                        prev_main,
                        kind: RevertSettleKind::Revert(valid_targets),
                    });
                } else if is_new(&c.id) {
                    // Valid reverts targeting any live landing (known or pending)
                    // are never counted as external (R-09).
                    plan.external += 1;
                }
            }
        }
    }

    record_landing_changes(
        batch,
        kinds,
        step_no,
        &parsed,
        prior_rev_by,
        in_batch_rev_by,
        &mut plan,
    );
    Ok(plan)
}

fn record_landing_changes(
    batch: &StepBatch,
    kinds: &[CommitKind],
    step_no: i64,
    parsed: &ParsedBatch<'_>,
    prior_rev_by: BTreeMap<String, Vec<usize>>,
    in_batch_rev_by: HashMap<usize, Vec<usize>>,
    plan: &mut BatchPlan,
) {
    let mut anc_cache: HashMap<usize, HashSet<usize>> = HashMap::new();
    for (target, rev_idxs) in prior_rev_by {
        if let Some(best) = pick_min_in_dag(batch, &parsed.by_id, &rev_idxs, &mut anc_cache) {
            plan.prior_commit_reverts.push(PriorCommitRevert {
                target,
                reverted_by: batch.commits[best].id.clone(),
                reverted_step: step_no,
                reverted_ord: parsed.ord_of[best],
            });
        }
    }

    for (idx, c) in batch.commits.iter().enumerate() {
        let CommitKind::Landing { change, version } = &kinds[idx] else {
            continue;
        };
        let best_rev = in_batch_rev_by
            .get(&idx)
            .and_then(|rs| pick_min_in_dag(batch, &parsed.by_id, rs, &mut anc_cache));
        let (reverted_by, reverted_step, reverted_ord) = match best_rev {
            Some(r_idx) => (
                Some(batch.commits[r_idx].id.clone()),
                Some(step_no),
                Some(parsed.ord_of[r_idx]),
            ),
            None => (None, None, None),
        };
        plan.inserts.push(BatchInsert {
            main_commit: c.id.clone(),
            change_id: change.clone(),
            version: version.clone(),
            step_no,
            batch_ord: parsed.ord_of[idx],
            on_first_parent: c.id == batch.tip_id,
            reverted_by,
            reverted_step,
            reverted_ord,
            who: from_commit(&c.author, &c.message),
            prev_main: c.parents.first().cloned(),
        });
    }
    plan.inserts.sort_by_key(|ins| ins.batch_ord);
}

#[cfg(test)]
pub(crate) fn eval_batch(
    prior: &impl PriorTrunk,
    batch: &StepBatch,
    step_no: i64,
    new_commits: Option<&HashSet<&str>>,
) -> Result<BatchPlan> {
    let kinds = parse_batch_kinds(batch);
    eval_batch_parsed(prior, batch, &kinds, step_no, new_commits)
}

#[cfg(test)]
#[path = "trunk_step_tests.rs"]
mod tests;
