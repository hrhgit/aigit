//! Per-item reconciliation for a failing unit: compares currently failing items
//! against stored `failures`, reuses already-attributed culprits for items that
//! are still failing, bisects new / `pending` / `flaky` items (up to
//! [`MAX_ITEMS_PER_ROUND`] per round, compile items first), and drops items
//! that passed.

use crate::Result;
use crate::bisect::{
    BisectOpts, BisectResult, EvalCtx, MAX_ITEMS_PER_ROUND, UnitProbe, bisect_item,
};
use crate::config::TestUnit;
use crate::deliver;
use crate::engine::{RoundBase, UnitSummary};
use crate::item::{Item, extract_items};
use crate::round_commit::maybe_set_alarm;
use crate::runner::RunOutcome;
use crate::state::{BlockRecord, FailureRow, derive_block_summary};
use std::collections::BTreeMap;

pub(crate) struct FailedEval {
    pub rec: BlockRecord,
    pub failures: Vec<FailureRow>,
    pub summary: UnitSummary,
    /// True when `@all` was deduplicated against named blocks already tracking the same culprit.
    pub skip_upsert: bool,
}

/// Evaluate a failed unit by reconciling its current failure items against
/// `failures` (both `full` and `fast` rows for this block).
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_failed_unit(
    ctx: &mut EvalCtx<'_>,
    base: &RoundBase,
    unit: &TestUnit,
    mut rec: BlockRecord,
    cached: bool,
    same_definition: bool,
    outcome: RunOutcome,
) -> Result<FailedEval> {
    let prev_state = rec.state.clone();
    let prev_tested = rec.last_tested_commit.clone();
    let report_error = outcome.report_error.clone();
    rec.last_tested_commit = Some(base.main.clone());
    rec.updated_at = crate::now();
    if !outcome.timed_out {
        rec.set_report_error(report_error.clone());
    }

    // Timeout has Verdict::Unknown: record as timed out without bisecting.
    if outcome.timed_out {
        return eval_timeout(ctx, base, rec, prev_state, cached, report_error, outcome);
    }

    let existing_rows = load_reusable_rows(ctx, &unit.key, &base.main, same_definition)?;
    let items = extract_items(&outcome);
    let block_tested = same_definition
        .then_some(prev_tested.as_deref())
        .flatten()
        .filter(|&c| c != base.main.as_str());
    let block_passed = rec.last_passed_commit.as_deref();
    let now = crate::now();

    let mut new_rows: Vec<FailureRow> = Vec::with_capacity(items.len());
    let mut searched_this_round = 0usize;
    let mut primary_outcome: Option<RunOutcome> = None;

    for item in items {
        let item_key = item.key();
        let old = existing_rows.get(&item_key);
        if let Some(prev) = old
            && prev.searched
            && matches!(prev.state.as_str(), "failing" | "unresolved")
        {
            let mut kept = prev.clone();
            kept.source = "full".to_string();
            kept.item = item;
            kept.updated_at = now;
            if let Some(c) = kept.culprit_commit.as_deref() {
                let owner = deliver::resolve_culprit_owner(ctx.repo, c);
                kept.culprit_change = owner.change;
                kept.culprit_dir = owner.dir;
                kept.culprit_external = owner.external;
            }
            new_rows.push(kept);
            continue;
        }

        let item_good = old.and_then(|r| r.last_good_commit.as_deref());
        let hint = item_good.or(block_tested).or(block_passed);
        let hint_confirmed_good = item_good.is_some() || (hint.is_some() && hint == block_passed);

        if hint.is_none() && block_passed.is_none() {
            new_rows.push(FailureRow {
                source: "full".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "failing".to_string(),
                since_commit: base.main.clone(),
                last_good_commit: None,
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            });
            continue;
        }

        if searched_this_round >= MAX_ITEMS_PER_ROUND {
            new_rows.push(FailureRow {
                source: "full".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "pending".to_string(),
                since_commit: old
                    .map(|r| r.since_commit.clone())
                    .unwrap_or_else(|| base.main.clone()),
                last_good_commit: item_good.or(block_passed).map(str::to_string),
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: false,
                updated_at: now,
            });
            continue;
        }

        searched_this_round += 1;
        let mut probe = UnitProbe { ctx, unit };
        let res = bisect_item(
            &mut probe,
            &item,
            &base.main,
            BisectOpts {
                hint_good: hint,
                hint_confirmed_good,
                floor_good: block_passed,
                require_baseline: true,
                check_latest_main: true,
                ..BisectOpts::default()
            },
        )?;
        let row = match res {
            BisectResult::Culprit {
                commit,
                last_good,
                outcome: item_out,
            } => {
                if primary_outcome.is_none()
                    && let Some(o) = item_out
                {
                    primary_outcome = Some(*o);
                }
                let owner = deliver::resolve_culprit_owner(ctx.repo, &commit);
                FailureRow {
                    source: "full".to_string(),
                    block_key: unit.key.clone(),
                    item_key,
                    item,
                    state: "failing".to_string(),
                    since_commit: commit.clone(),
                    last_good_commit: Some(last_good),
                    culprit_commit: Some(commit),
                    culprit_change: owner.change,
                    culprit_dir: owner.dir,
                    culprit_external: owner.external,
                    candidates: Vec::new(),
                    searched: true,
                    updated_at: now,
                }
            }
            BisectResult::Candidates { commits, last_good } => FailureRow {
                source: "full".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "unresolved".to_string(),
                since_commit: base.main.clone(),
                last_good_commit: Some(last_good),
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: commits,
                searched: true,
                updated_at: now,
            },
            BisectResult::Flaky => FailureRow {
                source: "full".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "flaky".to_string(),
                since_commit: old
                    .map(|r| r.since_commit.clone())
                    .unwrap_or_else(|| base.main.clone()),
                last_good_commit: item_good.or(block_passed).map(str::to_string),
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            },
            BisectResult::HistoryRewritten | BisectResult::FixedOnLatest => FailureRow {
                source: "full".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "failing".to_string(),
                since_commit: base.main.clone(),
                last_good_commit: block_passed.map(str::to_string),
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            },
        };
        new_rows.push(row);
    }

    let derived = derive_block_summary(Some(ctx.repo), &new_rows);
    let all_flaky = !new_rows.is_empty() && new_rows.iter().all(|r| r.state == "flaky");

    // Dedup `@all` when every attributed culprit is already tracked by a named block.
    let attributed_culprits: Vec<&str> = new_rows
        .iter()
        .filter(|r| r.state == "failing")
        .filter_map(|r| r.culprit_commit.as_deref())
        .collect();
    if unit.key == "@all"
        && !all_flaky
        && !attributed_culprits.is_empty()
        && attributed_culprits
            .iter()
            .all(|c| tracked_by_named_block(base, c))
    {
        return Ok(FailedEval {
            rec,
            failures: Vec::new(),
            summary: UnitSummary {
                block: unit.name.clone(),
                state: "failing".to_string(),
                cached,
                timed_out: false,
                not_run: false,
                culprit: derived.culprit_commit,
                failed_tests: derived.failed_tests,
                report_error,
                unverified: false,
            },
            skip_upsert: true,
        });
    }

    let effective_tail = primary_outcome
        .as_ref()
        .map(|o| o.output_tail.clone())
        .unwrap_or_else(|| outcome.output_tail.clone());

    if all_flaky {
        let since = (prev_state == "flaky")
            .then(|| rec.first_failed_commit.clone())
            .flatten()
            .unwrap_or_else(|| base.main.clone());
        rec.state = "flaky".to_string();
        rec.first_failed_commit = Some(since);
        rec.last_good_commit = rec.last_passed_commit.clone();
        rec.subsequent_failures = 0;
        rec.timed_out = false;
        rec.output_tail = effective_tail;
        (rec.alarm_text, rec.alarm_since) = (None, None);
    } else if prev_state == "failing" {
        let is_new = if base.suite_only {
            base.is_new_commit
        } else {
            base.is_new_part_commit
        };
        if is_new {
            rec.subsequent_failures += 1;
        }
        rec.timed_out = false;
        rec.output_tail = effective_tail;
        if rec.first_failed_commit.is_none() {
            rec.first_failed_commit = derived
                .culprit_commit
                .clone()
                .or_else(|| Some(base.main.clone()));
        }
        maybe_set_alarm(
            &mut rec,
            derived.culprit_commit.as_deref(),
            ctx.config.alarm_after,
        );
    } else {
        rec.state = "failing".to_string();
        rec.first_failed_commit = derived
            .culprit_commit
            .clone()
            .or_else(|| Some(base.main.clone()));
        rec.last_good_commit = rec.last_passed_commit.clone();
        rec.subsequent_failures = 0;
        rec.timed_out = false;
        rec.output_tail = effective_tail;
        (rec.alarm_text, rec.alarm_since) = (None, None);
    }

    push_confirmed_compile_checks(ctx, unit, &outcome, &new_rows);

    let summary = summary_from(&rec, &derived, cached, report_error);
    Ok(FailedEval {
        rec,
        failures: new_rows,
        summary,
        skip_upsert: false,
    })
}

fn eval_timeout(
    ctx: &EvalCtx<'_>,
    base: &RoundBase,
    mut rec: BlockRecord,
    prev_state: String,
    cached: bool,
    report_error: Option<String>,
    outcome: RunOutcome,
) -> Result<FailedEval> {
    let is_new = if base.suite_only {
        base.is_new_commit
    } else {
        base.is_new_part_commit
    };
    if prev_state == "failing" {
        if is_new {
            rec.subsequent_failures += 1;
        }
    } else {
        rec.state = "failing".to_string();
        rec.first_failed_commit = Some(base.main.clone());
        rec.last_good_commit = rec.last_passed_commit.clone();
        rec.subsequent_failures = 0;
        (rec.alarm_text, rec.alarm_since) = (None, None);
    }
    rec.timed_out = true;
    rec.output_tail = outcome.output_tail;
    let existing = ctx.db.list_block_failures(&rec.block_key)?;
    let failures = if prev_state == "failing" && !existing.is_empty() {
        existing
            .into_iter()
            .filter(|r| r.source == "full")
            .collect()
    } else {
        vec![FailureRow {
            source: "full".to_string(),
            block_key: rec.block_key.clone(),
            item_key: Item::Block.key(),
            item: Item::Block,
            state: "failing".to_string(),
            since_commit: base.main.clone(),
            last_good_commit: rec.last_passed_commit.clone(),
            culprit_commit: None,
            culprit_change: None,
            culprit_dir: None,
            culprit_external: false,
            candidates: Vec::new(),
            searched: true,
            updated_at: crate::now(),
        }]
    };
    let derived = derive_block_summary(Some(ctx.repo), &failures);
    if prev_state == "failing" {
        maybe_set_alarm(
            &mut rec,
            derived.culprit_commit.as_deref(),
            ctx.config.alarm_after,
        );
    }
    let summary = summary_from(&rec, &derived, cached, report_error);
    Ok(FailedEval {
        rec,
        failures,
        summary,
        skip_upsert: false,
    })
}

fn load_reusable_rows(
    ctx: &EvalCtx<'_>,
    block_key: &str,
    main: &str,
    same_definition: bool,
) -> Result<BTreeMap<String, FailureRow>> {
    let mut map: BTreeMap<String, FailureRow> = BTreeMap::new();
    if !same_definition {
        return Ok(map);
    }
    for row in ctx.db.list_block_failures(block_key)? {
        let valid_ancestry = match row.culprit_commit.as_deref() {
            Some(c) => ctx.repo.is_ancestor(c, main).unwrap_or(false),
            None => ctx
                .repo
                .is_ancestor(&row.since_commit, main)
                .unwrap_or(false),
        };
        if !valid_ancestry {
            continue;
        }
        let replace = match map.get(&row.item_key) {
            None => true,
            Some(existing) => {
                (!existing.searched && row.searched)
                    || (existing.culprit_commit.is_none() && row.culprit_commit.is_some())
                    || (existing.source != "full" && row.source == "full" && row.searched)
            }
        };
        if replace {
            map.insert(row.item_key.clone(), row);
        }
    }
    Ok(map)
}

fn push_confirmed_compile_checks(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    outcome: &RunOutcome,
    rows: &[FailureRow],
) {
    if outcome.diagnostics.is_empty() {
        return;
    }
    let mut by_culprit: BTreeMap<String, Vec<aigit_plugin_kit::diagnostics::Diagnostic>> =
        BTreeMap::new();
    for diag in &outcome.diagnostics {
        let item = Item::from_diagnostic(diag);
        if let Some(row) = rows
            .iter()
            .find(|r| r.state == "failing" && r.item == item && r.culprit_commit.is_some())
            && let Some(commit) = &row.culprit_commit
        {
            by_culprit
                .entry(commit.clone())
                .or_default()
                .push(diag.clone());
        }
    }
    for (commit, diagnostics) in by_culprit {
        let owner = deliver::resolve_culprit_owner(ctx.repo, &commit);
        if let Some(local_dir) = owner.local_dir {
            ctx.confirmed.push(aigit_plugin_kit::diagnostics::Check {
                block: unit.key.clone(),
                command: unit.cmd.clone(),
                diagnostics,
                culprit: Some(commit),
                dir: Some(local_dir),
                ..Default::default()
            });
        }
    }
}

fn tracked_by_named_block(base: &RoundBase, commit: &str) -> bool {
    base.existing_failures.iter().any(|(key, rows)| {
        !base.pruned_keys.contains(key)
            && key != "@all"
            && base.existing.get(key).is_some_and(|b| b.state == "failing")
            && rows
                .iter()
                .any(|r| r.state == "failing" && r.culprit_commit.as_deref() == Some(commit))
    })
}

pub(crate) fn summary_from(
    rec: &BlockRecord,
    derived: &crate::state::DerivedFailureSummary,
    cached: bool,
    report_error: Option<String>,
) -> UnitSummary {
    UnitSummary {
        block: rec.display_name.clone(),
        state: rec.state.clone(),
        cached,
        timed_out: rec.timed_out,
        not_run: false,
        culprit: derived.culprit_commit.clone(),
        failed_tests: derived.failed_tests.clone(),
        report_error,
        unverified: false,
    }
}
