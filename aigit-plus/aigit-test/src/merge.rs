//! Combining compatible test blocks that share a `merge` command prefix.
//!
//! When two or more uncached, non-readfs, non-JUnit blocks share the same
//! `aigit-test.block.<name>.merge` prefix, they execute in a single command
//! invocation (`<prefix> <args1> <args2> ...`). If that merged run passes,
//! every block in the batch records a pass and caches the outcome under its
//! own cache key. If it fails or times out, each block runs individually so
//! failure attribution, bisect, and output tails stay exact.

use crate::Result;
use crate::bisect::{EvalCtx, EvalResult, ReadsOutcome};
use crate::config::TestUnit;
use crate::engine::{FastPrecheck, RoundBase, eval_unit, precheck_fast_compile, settle_eval};
use crate::evidence::Evidence;
use crate::round_commit::RoundPlan;
use std::collections::{BTreeMap, BTreeSet};

/// Run `units`, merging eligible groups that share the same `merge` prefix.
pub(crate) fn run_batch(
    ctx: &mut EvalCtx<'_>,
    ev: &Evidence,
    base: &RoundBase,
    units: &[TestUnit],
    round: &mut RoundPlan,
) -> Result<()> {
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (idx, unit) in units.iter().enumerate() {
        let Some((prefix, _)) = unit.merge.as_ref() else {
            continue;
        };
        if unit.report.is_empty() && !(ctx.tracks_reads(unit) && ctx.has_readfs()) {
            groups.entry(prefix.as_str()).or_default().push(idx);
        }
    }
    let mut handled: BTreeSet<usize> = BTreeSet::new();
    for (idx, unit) in units.iter().enumerate() {
        if handled.contains(&idx) {
            continue;
        }
        let Some(indices) = unit
            .merge
            .as_ref()
            .and_then(|(prefix, _)| groups.get(prefix.as_str()))
            .filter(|v| v.len() >= 2 && v.contains(&idx))
        else {
            eval_unit(ctx, ev, base, unit, round)?;
            continue;
        };
        handled.extend(indices.iter().copied());
        let batch: Vec<&TestUnit> = indices.iter().map(|&i| &units[i]).collect();
        run_merge_group(ctx, ev, base, &batch, round)?;
    }
    Ok(())
}

fn run_merge_group(
    ctx: &mut EvalCtx<'_>,
    ev: &Evidence,
    base: &RoundBase,
    batch: &[&TestUnit],
    round: &mut RoundPlan,
) -> Result<()> {
    let mut pending: Vec<(&TestUnit, String, bool)> = Vec::new();
    for &unit in batch {
        let is_recheck = ev.rechecks.contains(&unit.key);
        match precheck_fast_compile(ctx, unit, &base.main)? {
            FastPrecheck::Failed(fast_eval) => {
                settle_eval(ctx, ev, base, unit, *fast_eval, is_recheck, round)?;
                continue;
            }
            FastPrecheck::Passed => {
                round.clear_fast_failures.insert(unit.key.clone());
            }
            FastPrecheck::NotConfigured => {}
        }
        let (key, hit) = ctx.cached_result(unit, &base.main, "testing", true, is_recheck)?;
        if let Some(outcome) = hit {
            ctx.attempts.extend(outcome.attempt.iter().cloned());
            let eval = EvalResult {
                outcome,
                cached: true,
                reads: ReadsOutcome::Unavailable,
            };
            settle_eval(ctx, ev, base, unit, eval, is_recheck, round)?;
        } else {
            pending.push((unit, key, is_recheck));
        }
    }
    if pending.len() < 2 {
        for (unit, _, _) in pending {
            eval_unit(ctx, ev, base, unit, round)?;
        }
        return Ok(());
    }
    let (prefix, _) = pending[0].0.merge.as_ref().expect("merge group has prefix");
    let mut cmd = prefix.clone();
    let mut names = Vec::with_capacity(pending.len());
    for (unit, _, _) in &pending {
        let (_, args) = unit.merge.as_ref().expect("merge group has args");
        cmd.push(' ');
        cmd.push_str(args);
        names.push(unit.name.as_str());
    }
    let label = names.join(",");
    let keys: Vec<_> = pending
        .iter()
        .map(|(unit, _, _)| unit.key.as_str())
        .collect();
    let outcome = ctx.run_merged(&label, &keys, &cmd, &base.main)?;
    if outcome.passed && !outcome.timed_out {
        for (unit, key, is_recheck) in pending {
            ctx.remember(&key, unit, &outcome)?;
            let eval = EvalResult {
                outcome: outcome.clone(),
                cached: false,
                reads: ReadsOutcome::Disabled,
            };
            settle_eval(ctx, ev, base, unit, eval, is_recheck, round)?;
        }
        return Ok(());
    }
    for (unit, _, _) in pending {
        eval_unit(ctx, ev, base, unit, round)?;
    }
    Ok(())
}
