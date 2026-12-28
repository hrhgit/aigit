//! Per-item blame search: checks latest main, finds a good baseline, runs
//! `git bisect skip`-style binary search, replays the earliest bad commit's
//! fix across hidden `Unknown` commits, confirms boundaries (for tests/blocks),
//! and drills into merge side branches.

mod eval;
mod probe;
mod rerun_eval;

pub use eval::{EvalCtx, EvalResult, ReadsOutcome};
pub use probe::{
    BisectOpts, BisectResult, DEFAULT_WALK_LIMIT, ItemProbe, MAX_ITEMS_PER_ROUND, ProbeOutcome,
    UnitProbe,
};
pub(crate) use rerun_eval::compiler_command;
pub use rerun_eval::{CACHE_VERSION, merge_detached};

use crate::Result;
use crate::config::TestUnit;
use crate::item::{Item, Verdict};
use crate::runner::RunOutcome;
use std::collections::{HashMap, HashSet};

/// Trace `item` (known `Bad` on `bad_commit`) back to its introducing landing.
pub fn bisect_item(
    probe: &mut impl ItemProbe,
    item: &Item,
    bad_commit: &str,
    opts: BisectOpts<'_>,
) -> Result<BisectResult> {
    // 1. Check latest main first: if main moved forward and fixed this item, stop.
    if opts.check_latest_main
        && let Some(latest) = probe.repo().main_commit()?
        && latest != bad_commit
    {
        let res = probe.eval(item, &latest, "bisecting", true)?;
        if res.verdict == Verdict::Good {
            return Ok(BisectResult::FixedOnLatest);
        }
    }

    // 2. Locate a good starting commit and the earliest known bad commit.
    let mut known: HashMap<String, Verdict> = HashMap::new();
    known.insert(bad_commit.to_string(), Verdict::Bad);
    let Some((good, earliest_bad)) = find_bounds(probe, item, bad_commit, &opts, &mut known)?
    else {
        return Ok(BisectResult::HistoryRewritten);
    };

    let Some(after) = probe.repo().first_parent_chain(&good, &earliest_bad)? else {
        return Ok(BisectResult::HistoryRewritten);
    };
    if after.is_empty() {
        return Ok(BisectResult::HistoryRewritten);
    }
    let chain: Vec<String> = std::iter::once(good).chain(after).collect();
    let tip_key = probe.cache_id(item, &earliest_bad)?;

    // For non-compile items with a multi-commit batch, confirm the tip once fresh
    // before bisecting so transient flakes stop in 1 retry.
    let mut pre_confirmed_tip: Option<(Option<String>, Option<RunOutcome>)> = None;
    if !item.is_compile() && chain.len() > 2 {
        let res = probe.eval(item, &earliest_bad, "confirming", false)?;
        if res.verdict == Verdict::Good {
            if let Some(key) = &tip_key {
                probe.purge_cache(item, &earliest_bad, key);
            }
            return Ok(BisectResult::Flaky);
        }
        if res.verdict == Verdict::Bad {
            pre_confirmed_tip = Some((tip_key.clone(), res.outcome));
        }
    }

    let (mut cur_good, mut cur_bad, mut cur_outcome) = match narrow_chain(
        probe,
        item,
        &chain,
        &mut known,
        tip_key.as_deref(),
        pre_confirmed_tip,
    )? {
        BisectResult::Culprit {
            commit,
            last_good,
            outcome,
        } => (last_good, commit, outcome),
        other => return Ok(other),
    };

    // 6. Drill into merge side branches when the culprit step is a merge commit.
    while let Some(step) = drill_merge_culprit(probe, item, &cur_good, &cur_bad)? {
        match step {
            DrillStep::Culprit { good, bad, outcome } => {
                cur_good = good;
                cur_bad = bad;
                cur_outcome = outcome;
            }
            DrillStep::Candidates { commits, last_good } => {
                return Ok(BisectResult::Candidates { commits, last_good });
            }
            DrillStep::Flaky => return Ok(BisectResult::Flaky),
        }
    }

    Ok(BisectResult::Culprit {
        commit: cur_bad,
        last_good: cur_good,
        outcome: cur_outcome,
    })
}

/// Convenience wrapper for whole-unit bisect callers (uses `Item::Block`).
pub fn bisect_unit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    last_good: &str,
    bad_commit: &str,
) -> Result<BisectResult> {
    let mut probe = UnitProbe { ctx, unit };
    bisect_item(
        &mut probe,
        &Item::Block,
        bad_commit,
        BisectOpts {
            hint_good: Some(last_good),
            hint_confirmed_good: true,
            floor_good: Some(last_good),
            require_baseline: true,
            check_latest_main: false,
            ..BisectOpts::default()
        },
    )
}

fn find_bounds(
    probe: &mut impl ItemProbe,
    item: &Item,
    bad_commit: &str,
    opts: &BisectOpts<'_>,
    known: &mut HashMap<String, Verdict>,
) -> Result<Option<(String, String)>> {
    let mut earliest_bad = bad_commit.to_string();
    let start = if let Some(hint) = opts.hint_good {
        if hint == bad_commit {
            opts.floor_good.filter(|&f| f != bad_commit)
        } else {
            Some(hint)
        }
    } else {
        opts.floor_good.filter(|&f| f != bad_commit)
    };

    if let Some(hint) = start {
        if !probe.repo().is_ancestor(hint, &earliest_bad)? {
            return Ok(None);
        }
        if opts.hint_confirmed_good && opts.hint_good == Some(hint) {
            known.insert(hint.to_string(), Verdict::Good);
            return Ok(Some((hint.to_string(), earliest_bad)));
        }
        let verdict = probe.eval(item, hint, "bisecting", true)?.verdict;
        known.insert(hint.to_string(), verdict);
        match verdict {
            Verdict::Good => return Ok(Some((hint.to_string(), earliest_bad))),
            Verdict::Bad => earliest_bad = hint.to_string(),
            Verdict::Unknown => {}
        }
        return walk_back_to_good(
            probe,
            item,
            hint,
            earliest_bad,
            opts.floor_good,
            opts.max_walk_back,
            known,
        );
    }

    if opts.require_baseline {
        return Ok(None);
    }
    walk_back_to_good(
        probe,
        item,
        bad_commit,
        earliest_bad,
        None,
        opts.max_walk_back,
        known,
    )
}

fn walk_back_to_good(
    probe: &mut impl ItemProbe,
    item: &Item,
    from: &str,
    mut earliest_bad: String,
    floor_good: Option<&str>,
    max_walk_back: usize,
    known: &mut HashMap<String, Verdict>,
) -> Result<Option<(String, String)>> {
    let mut cur = from.to_string();
    for _ in 0..max_walk_back {
        let Some(parent) = probe.repo().commit(&format!("{cur}^1"))? else {
            break;
        };
        if floor_good == Some(parent.as_str()) {
            known.insert(parent.clone(), Verdict::Good);
            return Ok(Some((parent, earliest_bad)));
        }
        let verdict = if let Some(&v) = known.get(&parent) {
            v
        } else {
            let v = probe.eval(item, &parent, "bisecting", true)?.verdict;
            known.insert(parent.clone(), v);
            v
        };
        match verdict {
            Verdict::Good => return Ok(Some((parent, earliest_bad))),
            Verdict::Bad => earliest_bad = parent.clone(),
            Verdict::Unknown => {}
        }
        cur = parent;
    }
    if let Some(floor) = floor_good
        && probe.repo().is_ancestor(floor, &earliest_bad)?
    {
        known.insert(floor.to_string(), Verdict::Good);
        return Ok(Some((floor.to_string(), earliest_bad)));
    }
    Ok(None)
}

/// Steps 3, 4, and 5 on a linear chain `[good, ..., bad]`.
fn narrow_chain(
    probe: &mut impl ItemProbe,
    item: &Item,
    chain: &[String],
    known: &mut HashMap<String, Verdict>,
    tip_key: Option<&str>,
    pre_confirmed_tip: Option<(Option<String>, Option<RunOutcome>)>,
) -> Result<BisectResult> {
    // 3. `git bisect skip`-style search over `chain`.
    let (mut lo, mut hi) = skip_bisect(0, chain.len() - 1, |idx| {
        let commit = &chain[idx];
        if let Some(&v) = known.get(commit) {
            return Ok(v);
        }
        let v = probe.eval(item, commit, "bisecting", true)?.verdict;
        known.insert(commit.clone(), v);
        Ok(v)
    })?;

    // 4. If `Unknown` commits sit between `lo` (Good) and `hi` (earliest Bad = F),
    // merge F's changes (using `F^1` as base) onto each unknown commit and keep bisecting.
    let mut probe_commits: HashMap<usize, String> = HashMap::new();
    let mut fix_is_culprit = false;
    if hi - lo > 1 {
        let orig_lo = lo;
        let orig_hi = hi;
        let fix = chain[hi].clone();
        if let Some(fix_parent) = probe.repo().commit(&format!("{fix}^1"))? {
            let mut eval_with_fix = |idx: usize| -> Result<Verdict> {
                let commit = &chain[idx];
                if commit == &fix_parent {
                    probe_commits.insert(idx, fix.clone());
                    return Ok(Verdict::Bad);
                }
                let ours_tree = probe.repo().tree_of(commit)?;
                let Some(detached) = merge_detached(
                    probe.repo(),
                    &fix_parent,
                    &ours_tree,
                    &fix,
                    commit,
                    "aigit-test: bisect with fix",
                )?
                else {
                    return Ok(Verdict::Unknown);
                };
                probe_commits.insert(idx, detached.clone());
                Ok(probe.eval(item, &detached, "bisecting", true)?.verdict)
            };
            let (lo2, hi2) = skip_bisect(lo, hi, &mut eval_with_fix)?;
            if lo2 == orig_lo {
                // No intermediate commit tested Good with F applied: verify whether F's
                // own diff introduces the failure on top of `chain[orig_lo]`.
                match eval_with_fix(orig_lo)? {
                    Verdict::Good => {
                        lo = lo2;
                        hi = hi2;
                    }
                    Verdict::Bad => {
                        fix_is_culprit = true;
                        lo = orig_lo;
                        hi = orig_hi;
                        probe_commits.clear();
                    }
                    Verdict::Unknown => {
                        return Ok(BisectResult::Candidates {
                            commits: chain[lo2 + 1..=orig_hi].to_vec(),
                            last_good: chain[lo2].clone(),
                        });
                    }
                }
            } else {
                lo = lo2;
                hi = hi2;
            }
        }
        if !fix_is_culprit && hi - lo > 1 {
            return Ok(BisectResult::Candidates {
                commits: chain[lo + 1..=hi].to_vec(),
                last_good: chain[lo].clone(),
            });
        }
    }

    // 5. Boundary confirmation: compile items skip confirmation; tests/blocks confirm 2x each side.
    let good_commit = chain[lo].clone();
    let bad_commit = chain[hi].clone();
    if item.is_compile() {
        return Ok(BisectResult::Culprit {
            commit: bad_commit,
            last_good: good_commit,
            outcome: None,
        });
    }
    let good_probe = probe_commits
        .get(&lo)
        .map(String::as_str)
        .unwrap_or(&good_commit);
    let bad_probe = probe_commits
        .get(&hi)
        .map(String::as_str)
        .unwrap_or(&bad_commit);
    confirm_boundary(
        probe,
        item,
        &good_commit,
        &bad_commit,
        good_probe,
        bad_probe,
        tip_key,
        pre_confirmed_tip,
    )
}

/// Binary search over `[lo..=hi]` skipping `Unknown` indices until no untested
/// index remains between the latest `Good` (`lo`) and earliest `Bad` (`hi`).
fn skip_bisect(
    mut lo: usize,
    mut hi: usize,
    mut judge: impl FnMut(usize) -> Result<Verdict>,
) -> Result<(usize, usize)> {
    let mut unknown = HashSet::new();
    loop {
        let avail: Vec<usize> = ((lo + 1)..hi).filter(|i| !unknown.contains(i)).collect();
        if avail.is_empty() {
            return Ok((lo, hi));
        }
        let target = lo + (hi - lo) / 2;
        let mid = *avail
            .iter()
            .min_by_key(|&&i| i.abs_diff(target))
            .expect("avail is non-empty");
        match judge(mid)? {
            Verdict::Good => lo = mid,
            Verdict::Bad => hi = mid,
            Verdict::Unknown => {
                unknown.insert(mid);
            }
        }
    }
}

enum DrillStep {
    Culprit {
        good: String,
        bad: String,
        outcome: Option<Box<RunOutcome>>,
    },
    Candidates {
        commits: Vec<String>,
        last_good: String,
    },
    Flaky,
}

fn drill_merge_culprit(
    probe: &mut impl ItemProbe,
    item: &Item,
    good: &str,
    bad: &str,
) -> Result<Option<DrillStep>> {
    for (branch_good, after) in probe.repo().merge_drill_chains(good, bad)? {
        let Some(branch_tip) = after.last() else {
            continue;
        };
        let tip_eval = probe.eval(item, branch_tip, "bisecting", true)?;
        if tip_eval.verdict != Verdict::Bad {
            continue;
        }
        if branch_good != good
            && probe
                .eval(item, &branch_good, "bisecting", true)?
                .verdict
                != Verdict::Good
        {
            continue;
        }
        let branch_tip_key = probe.cache_id(item, branch_tip)?;
        let pre = (!tip_eval.cached).then_some((branch_tip_key.clone(), tip_eval.outcome));
        let mut known = HashMap::new();
        known.insert(branch_good.clone(), Verdict::Good);
        known.insert(branch_tip.clone(), Verdict::Bad);
        let chain: Vec<String> = std::iter::once(branch_good).chain(after).collect();
        return Ok(Some(
            match narrow_chain(
                probe,
                item,
                &chain,
                &mut known,
                branch_tip_key.as_deref(),
                pre,
            )? {
                BisectResult::Culprit {
                    commit,
                    last_good,
                    outcome,
                } => DrillStep::Culprit {
                    good: last_good,
                    bad: commit,
                    outcome,
                },
                BisectResult::Candidates { commits, last_good } => {
                    DrillStep::Candidates { commits, last_good }
                }
                BisectResult::Flaky => DrillStep::Flaky,
                BisectResult::HistoryRewritten | BisectResult::FixedOnLatest => unreachable!(),
            },
        ));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
fn confirm_boundary(
    probe: &mut impl ItemProbe,
    item: &Item,
    good_commit: &str,
    bad_commit: &str,
    good_probe: &str,
    bad_probe: &str,
    tip_key: Option<&str>,
    pre_confirmed_tip: Option<(Option<String>, Option<RunOutcome>)>,
) -> Result<BisectResult> {
    let good_key = probe.cache_id(item, good_probe)?;
    let bad_key = probe.cache_id(item, bad_probe)?;
    let mut bad_runs: Vec<Option<RunOutcome>> = Vec::with_capacity(2);
    if let Some((pre_key, pre_out)) = pre_confirmed_tip
        && bad_key.is_some()
        && pre_key == bad_key
    {
        bad_runs.push(pre_out);
    }
    while bad_runs.len() < 2 {
        let res = probe.eval(item, bad_probe, "confirming", false)?;
        match res.verdict {
            Verdict::Bad => bad_runs.push(res.outcome),
            Verdict::Good => {
                purge_keys(
                    probe, item, good_probe, bad_probe, &good_key, &bad_key, tip_key,
                );
                return Ok(BisectResult::Flaky);
            }
            Verdict::Unknown => {
                return Ok(BisectResult::Candidates {
                    commits: vec![bad_commit.to_string()],
                    last_good: good_commit.to_string(),
                });
            }
        }
    }
    let mut good_runs: Vec<Option<RunOutcome>> = Vec::with_capacity(2);
    while good_runs.len() < 2 {
        let res = probe.eval(item, good_probe, "confirming", false)?;
        match res.verdict {
            Verdict::Good => good_runs.push(res.outcome),
            Verdict::Bad => {
                purge_keys(
                    probe, item, good_probe, bad_probe, &good_key, &bad_key, tip_key,
                );
                return Ok(BisectResult::Flaky);
            }
            Verdict::Unknown => {
                return Ok(BisectResult::Candidates {
                    commits: vec![bad_commit.to_string()],
                    last_good: good_commit.to_string(),
                });
            }
        }
    }
    if let (Some(key), Some(out)) = (&good_key, good_runs[1].as_ref()) {
        probe.remember_confirmed(key, out);
    }
    if let (Some(key), Some(out)) = (&bad_key, bad_runs[1].as_ref()) {
        probe.remember_confirmed(key, out);
    }
    Ok(BisectResult::Culprit {
        commit: bad_commit.to_string(),
        last_good: good_commit.to_string(),
        outcome: bad_runs.swap_remove(1).map(Box::new),
    })
}

fn purge_keys(
    probe: &mut impl ItemProbe,
    item: &Item,
    good_probe: &str,
    bad_probe: &str,
    good_key: &Option<String>,
    bad_key: &Option<String>,
    tip_key: Option<&str>,
) {
    if let Some(k) = good_key {
        probe.purge_cache(item, good_probe, k);
    }
    if let Some(k) = bad_key {
        probe.purge_cache(item, bad_probe, k);
    }
    if let Some(k) = tip_key {
        probe.purge_cache(item, bad_probe, k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_bisect_skips_unknowns_and_narrows_to_good_unknowns_bad() {
        let verdicts = [
            Verdict::Good,
            Verdict::Good,
            Verdict::Unknown,
            Verdict::Unknown,
            Verdict::Bad,
            Verdict::Bad,
        ];
        let (lo, hi) = skip_bisect(0, verdicts.len() - 1, |i| Ok(verdicts[i])).unwrap();
        assert_eq!((lo, hi), (1, 4));
    }
}
