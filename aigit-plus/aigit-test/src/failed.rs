//! A unit that failed this round: continue a known failure, or bisect a new
//! (or previously `flaky`) one to its culprit and stage the delivery.

use crate::Result;
use crate::bisect::{BisectResult, EvalCtx, bisect_unit};
use crate::config::TestUnit;
use crate::deliver::{self, PendingBlock};
use crate::engine::{RoundBase, UnitSummary};
use crate::regression;
use crate::round_commit::maybe_set_alarm;
use crate::runner::RunOutcome;
use crate::state::BlockRecord;

pub(crate) struct FailedEval {
    pub rec: BlockRecord,
    pub summary: UnitSummary,
    pub delivery: Option<(String, PendingBlock)>,
}

/// The failed tests (and their files) of `outcome`'s JUnit report, if any.
fn failed_from(
    ctx: &EvalCtx<'_>,
    unit: &TestUnit,
    o: &RunOutcome,
) -> Result<(Vec<String>, Vec<String>)> {
    match o.test_cases.as_deref() {
        Some(cases) => regression::failed_tests_for_run(ctx.db, &unit.key, cases),
        None => Ok((Vec::new(), Vec::new())),
    }
}

/// Evaluate a failed unit: continue an existing failure, or bisect a new
/// (or previously `flaky`) failure to pinpoint its culprit and stage delivery.
pub(crate) fn eval_failed_unit(
    ctx: &mut EvalCtx<'_>,
    base: &RoundBase,
    unit: &TestUnit,
    mut rec: BlockRecord,
    cached: bool,
    outcome: RunOutcome,
) -> Result<FailedEval> {
    let report_error = outcome.report_error.clone();
    rec.last_tested_commit = Some(base.main.clone());
    rec.updated_at = crate::now();
    if !outcome.timed_out {
        rec.set_report_error(report_error.clone());
    }
    if rec.state == "failing" {
        let delivery = continue_failing(ctx, base, unit, &mut rec, outcome)?;
        let summary = summary_from(&rec, cached, report_error);
        return Ok(FailedEval {
            rec,
            summary,
            delivery,
        });
    }

    // Newly failing, or previously `flaky` (re-check so a later deterministic
    // failure promotes to `failing` instead of staying hidden behind `flaky`).
    let prev_flaky_since = (rec.state == "flaky")
        .then(|| rec.first_failed_commit.clone())
        .flatten();
    let Some(last_good) = rec.last_passed_commit.clone() else {
        let failed = failed_from(ctx, unit, &outcome)?;
        start_failing(&mut rec, "failing", &base.main, None, outcome, failed);
        let summary = summary_from(&rec, cached, report_error);
        return Ok(FailedEval {
            rec,
            summary,
            delivery: None,
        });
    };
    let bisected = bisect_unit(ctx, unit, &last_good, &base.main)?;
    let ran = Ran {
        cached,
        report_error,
        outcome,
    };
    let since = prev_flaky_since.as_deref();
    let (summary, delivery) =
        apply_bisect_result(ctx, base, unit, &mut rec, last_good, since, ran, bisected)?;
    Ok(FailedEval {
        rec,
        summary,
        delivery,
    })
}

/// How the failing run on main went.
struct Ran {
    cached: bool,
    report_error: Option<String>,
    outcome: RunOutcome,
}

#[allow(clippy::too_many_arguments)]
fn apply_bisect_result(
    ctx: &EvalCtx<'_>,
    base: &RoundBase,
    unit: &TestUnit,
    rec: &mut BlockRecord,
    last_good: String,
    prev_flaky_since: Option<&str>,
    ran: Ran,
    bisected: BisectResult,
) -> Result<(UnitSummary, Option<(String, PendingBlock)>)> {
    let Ran {
        cached,
        report_error,
        outcome,
    } = ran;
    match bisected {
        BisectResult::Flaky => {
            let since = prev_flaky_since.unwrap_or(&base.main);
            let none = (Vec::new(), Vec::new());
            start_failing(rec, "flaky", since, Some(last_good), outcome, none);
            (rec.culprit_commit, rec.culprit_change, rec.culprit_dir) = (None, None, None);
            rec.culprit_external = false;
            (rec.alarm_text, rec.alarm_since) = (None, None);
            rec.clear_held();
            Ok((summary_from(rec, cached, report_error), None))
        }
        BisectResult::HistoryRewritten => {
            let failed = failed_from(ctx, unit, &outcome)?;
            start_failing(rec, "failing", &base.main, Some(last_good), outcome, failed);
            rec.culprit_commit = None;
            Ok((summary_from(rec, cached, report_error), None))
        }
        BisectResult::Culprit { commit, outcome } => {
            let (failed_tests, failed_files) = failed_from(ctx, unit, &outcome)?;
            if unit.key == "@all" && tracked_by_named_block(base, &commit) {
                // Keep `@all` out of `failing` in `block_state` so it will not
                // linger in `part` mode, while still reporting `failing` for this run.
                let summary = UnitSummary {
                    block: unit.name.clone(),
                    state: "failing".to_string(),
                    cached,
                    timed_out: outcome.timed_out,
                    culprit: Some(commit),
                    failed_tests,
                    report_error,
                    unverified: false,
                };
                return Ok((summary, None));
            }
            let failed = (failed_tests, failed_files);
            start_failing(rec, "failing", &commit, Some(last_good), outcome, failed);
            rec.culprit_commit = Some(commit.clone());
            let delivery = deliver::stage_failure_delivery(ctx.repo, ctx.config, rec, &commit);
            Ok((summary_from(rec, cached, report_error), delivery))
        }
    }
}

fn continue_failing(
    ctx: &EvalCtx<'_>,
    base: &RoundBase,
    unit: &TestUnit,
    rec: &mut BlockRecord,
    outcome: RunOutcome,
) -> Result<Option<(String, PendingBlock)>> {
    let is_new = if base.suite_only {
        base.is_new_commit
    } else {
        base.is_new_part_commit
    };
    if is_new {
        rec.subsequent_failures += 1;
    }
    if !outcome.timed_out {
        let (tests, files) = failed_from(ctx, unit, &outcome)?;
        rec.failed_tests = tests;
        if outcome.test_cases.is_some() {
            rec.failed_files = files;
        }
    }
    rec.timed_out = outcome.timed_out;
    rec.output_tail = outcome.output_tail;
    maybe_set_alarm(rec, ctx.config.alarm_after);
    if deliver::is_retryable_held(rec)
        && let Some(culprit) = rec.culprit_commit.clone()
    {
        return Ok(deliver::stage_failure_delivery(
            ctx.repo, ctx.config, rec, &culprit,
        ));
    }
    Ok(None)
}

fn tracked_by_named_block(base: &RoundBase, commit: &str) -> bool {
    base.existing.values().any(|b| {
        !base.pruned_keys.contains(&b.block_key)
            && b.block_key != "@all"
            && b.state == "failing"
            && b.culprit_commit.as_deref() == Some(commit)
    })
}

pub(crate) fn summary_from(
    rec: &BlockRecord,
    cached: bool,
    report_error: Option<String>,
) -> UnitSummary {
    UnitSummary {
        block: rec.display_name.clone(),
        state: rec.state.clone(),
        cached,
        timed_out: rec.timed_out,
        culprit: rec.culprit_commit.clone(),
        failed_tests: rec.failed_tests.clone(),
        report_error,
        unverified: false,
    }
}

fn start_failing(
    rec: &mut BlockRecord,
    state: &str,
    first: &str,
    last_good: Option<String>,
    outcome: RunOutcome,
    (failed_tests, failed_files): (Vec<String>, Vec<String>),
) {
    rec.state = state.to_string();
    rec.first_failed_commit = Some(first.to_string());
    rec.last_good_commit = last_good;
    rec.subsequent_failures = 0;
    rec.timed_out = outcome.timed_out;
    rec.output_tail = outcome.output_tail;
    rec.failed_tests = failed_tests;
    rec.failed_files = failed_files;
}
