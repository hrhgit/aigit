//! A unit that failed this round: continue a known failure, or bisect a new
//! (or previously `flaky`) one per item to its culprit and stage delivery.

use crate::Result;
use crate::bisect::{
    BisectOpts, BisectResult, EvalCtx, MAX_ITEMS_PER_ROUND, UnitProbe, bisect_item,
};
use crate::config::TestUnit;
use crate::deliver;
use crate::engine::{RoundBase, UnitSummary};
use crate::item::{Item, extract_items};
use crate::regression;
use crate::round_commit::maybe_set_alarm;
use crate::runner::RunOutcome;
use crate::state::BlockRecord;

pub(crate) struct FailedEval {
    pub rec: BlockRecord,
    pub summary: UnitSummary,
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
/// (or previously `flaky`) failure per item to pinpoint its culprit and stage delivery.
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
        continue_failing(ctx, base, unit, &mut rec, outcome)?;
        let summary = summary_from(&rec, cached, report_error);
        return Ok(FailedEval { rec, summary });
    }

    // Timeout has Verdict::Unknown: record as timed out without bisecting.
    if outcome.timed_out {
        let last_good = rec.last_passed_commit.clone();
        start_failing(
            &mut rec,
            "failing",
            &base.main,
            last_good,
            outcome,
            (Vec::new(), Vec::new()),
        );
        rec.culprit_commit = None;
        let summary = summary_from(&rec, cached, report_error);
        return Ok(FailedEval { rec, summary });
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
        return Ok(FailedEval { rec, summary });
    };

    let items = extract_items(&outcome);
    let mut results = Vec::new();
    for item in items.into_iter().take(MAX_ITEMS_PER_ROUND) {
        let mut probe = UnitProbe { ctx, unit };
        let res = bisect_item(
            &mut probe,
            &item,
            &base.main,
            BisectOpts {
                hint_good: Some(&last_good),
                hint_confirmed_good: true,
                floor_good: Some(&last_good),
                require_baseline: true,
                check_latest_main: true,
                ..BisectOpts::default()
            },
        )?;
        results.push((item, res));
    }
    let ran = Ran {
        cached,
        report_error,
        outcome,
    };
    let since = prev_flaky_since.as_deref();
    let summary = apply_item_results(ctx, base, unit, &mut rec, last_good, since, ran, results)?;
    Ok(FailedEval { rec, summary })
}

/// How the failing run on main went.
struct Ran {
    cached: bool,
    report_error: Option<String>,
    outcome: RunOutcome,
}

#[allow(clippy::too_many_arguments)]
fn apply_item_results(
    ctx: &mut EvalCtx<'_>,
    base: &RoundBase,
    unit: &TestUnit,
    rec: &mut BlockRecord,
    last_good: String,
    prev_flaky_since: Option<&str>,
    ran: Ran,
    results: Vec<(Item, BisectResult)>,
) -> Result<UnitSummary> {
    let Ran {
        cached,
        report_error,
        outcome,
    } = ran;
    let mut culprits: Vec<(Item, String, String, Option<Box<RunOutcome>>)> = Vec::new();
    let mut all_flaky = !results.is_empty();
    let mut all_fixed_on_latest = !results.is_empty();

    for (item, res) in results {
        match res {
            BisectResult::Culprit {
                commit,
                last_good: item_good,
                outcome: item_out,
            } => {
                all_flaky = false;
                all_fixed_on_latest = false;
                culprits.push((item, commit, item_good, item_out));
            }
            BisectResult::Flaky => {
                all_fixed_on_latest = false;
            }
            BisectResult::FixedOnLatest => {
                all_flaky = false;
            }
            BisectResult::Candidates { .. } | BisectResult::HistoryRewritten => {
                all_flaky = false;
                all_fixed_on_latest = false;
            }
        }
    }

    if all_flaky {
        let since = prev_flaky_since.unwrap_or(&base.main);
        let none = (Vec::new(), Vec::new());
        start_failing(rec, "flaky", since, Some(last_good), outcome, none);
        (rec.culprit_commit, rec.culprit_change, rec.culprit_dir) = (None, None, None);
        rec.culprit_external = false;
        (rec.alarm_text, rec.alarm_since) = (None, None);
        rec.clear_held();
        return Ok(summary_from(rec, cached, report_error));
    }

    if culprits.is_empty() || all_fixed_on_latest {
        let failed = failed_from(ctx, unit, &outcome)?;
        start_failing(rec, "failing", &base.main, Some(last_good), outcome, failed);
        rec.culprit_commit = None;
        rec.clear_held();
        return Ok(summary_from(rec, cached, report_error));
    }

    let (_, primary_commit, _, primary_outcome) = culprits[0].clone();
    let effective = primary_outcome
        .map(|o| *o)
        .unwrap_or_else(|| outcome.clone());
    let (failed_tests, failed_files) = failed_from(ctx, unit, &effective)?;
    if unit.key == "@all" && tracked_by_named_block(base, &primary_commit) {
        // Keep `@all` out of `failing` in `block_state` so it will not
        // linger in `part` mode, while still reporting `failing` for this run.
        return Ok(UnitSummary {
            block: unit.name.clone(),
            state: "failing".to_string(),
            cached,
            timed_out: effective.timed_out,
            not_run: false,
            culprit: Some(primary_commit),
            failed_tests,
            report_error,
            unverified: false,
        });
    }

    let confirmed_diags: Vec<_> = outcome
        .diagnostics
        .iter()
        .filter(|d| {
            culprits
                .iter()
                .any(|(it, c, _, _)| c == &primary_commit && *it == Item::from_diagnostic(d))
        })
        .cloned()
        .collect();
    let failed = (failed_tests, failed_files);
    start_failing(
        rec,
        "failing",
        &primary_commit,
        Some(last_good),
        effective,
        failed,
    );
    rec.culprit_commit = Some(primary_commit.clone());
    deliver::stage_failure_delivery(ctx.repo, ctx.config, rec, &primary_commit);
    if !confirmed_diags.is_empty() && rec.told_dir.is_some() {
        ctx.confirmed.push(aigit_plugin_kit::diagnostics::Check {
            block: unit.key.clone(),
            command: unit.cmd.clone(),
            diagnostics: confirmed_diags,
            culprit: Some(primary_commit),
            dir: rec.told_dir.clone(),
            ..Default::default()
        });
    }
    Ok(summary_from(rec, cached, report_error))
}

fn continue_failing(
    ctx: &mut EvalCtx<'_>,
    base: &RoundBase,
    unit: &TestUnit,
    rec: &mut BlockRecord,
    outcome: RunOutcome,
) -> Result<()> {
    // A new error on an already broken block does not inherit the old culprit.
    if !outcome.diagnostics.is_empty()
        && let Ok(previous) = crate::fast::previous(&ctx.repo.state_dir)
        && previous.definition == ctx.config.fingerprint
        && let Some(check) = previous.checks.into_iter().find(|c| {
            c.block == unit.key
                && same_compile_items(&c.diagnostics, &outcome.diagnostics)
                && c.culprit == rec.culprit_commit
                && c.dir == rec.culprit_dir
        })
        && ctx.repo.is_ancestor(&previous.main, &base.main)?
    {
        ctx.confirmed.push(check);
    }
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
        deliver::stage_failure_delivery(ctx.repo, ctx.config, rec, &culprit);
    }
    Ok(())
}

fn same_compile_items(
    a: &[aigit_plugin_kit::diagnostics::Diagnostic],
    b: &[aigit_plugin_kit::diagnostics::Diagnostic],
) -> bool {
    let set_a: std::collections::BTreeSet<_> = a.iter().map(Item::from_diagnostic).collect();
    let set_b: std::collections::BTreeSet<_> = b.iter().map(Item::from_diagnostic).collect();
    !set_a.is_empty() && set_a == set_b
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
        not_run: false,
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
