use super::{Finding, Report, Request};
use crate::bisect::EvalCtx;
use crate::config::TestUnit;
use crate::git::Repo;
use crate::item::{Item, Verdict, extract_items};
use crate::{Result, err, worker};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn items(request: &Request) -> Result<BTreeMap<String, Item>> {
    let mut cases = BTreeMap::new();
    for test in &request.tests {
        let item = Item::Test {
            class: test.class.clone(),
            name: test.name.clone(),
            file: test.file.clone(),
        };
        let key = item.key();
        if !request.keys.contains(&key) {
            return err("judge_key", "测试条目和请求的键不一致");
        }
        cases.insert(key, item);
    }
    if request
        .keys
        .iter()
        .any(|key| !key.starts_with("compile:") && !cases.contains_key(key))
    {
        return err("judge_kind", "判测试条目需要原始用例信息");
    }
    Ok(cases)
}

pub(super) fn check(
    repo: &Repo,
    request: &Request,
    cases: BTreeMap<String, Item>,
    report: &mut Report,
) -> Result<()> {
    if cases.is_empty() || !report.complete || !report.new.is_empty() {
        return Ok(());
    }
    worker::fast_round(repo, |fast, db, mut config, _| {
        let Some(unit) = config
            .units()
            .into_iter()
            .find(|u| u.key == request.block && u.rerun.is_some())
        else {
            return err("judge_rerun", format!("{} 没有配置单条复跑", request.block));
        };
        config.dir = fast.state_dir.join("work");
        config.read_set = false;
        let mut ctx = EvalCtx::new(fast, db, &config, &request.commit);
        ctx.fast_environment = Some(config.fingerprint.clone());
        for (key, item) in cases {
            let seen = repeat(&mut ctx, &unit, &item, &request.seen)?;
            if seen == Verdict::Bad {
                report.reproduced.insert(key.clone());
            }
            let verdict = repeat(&mut ctx, &unit, &item, &request.commit)?;
            report.verdicts.insert(key, verdict);
            report.complete &= seen != Verdict::Unknown && verdict != Verdict::Unknown;
        }
        if report.complete && report.verdicts.values().all(|v| *v == Verdict::Good) {
            let blocks = if config.suite_only(false) {
                config.required(false)
            } else {
                config.units()
            };
            for block in blocks {
                check_other_cases(&mut ctx, &block, request, report)?;
                if !report.complete || !report.new.is_empty() {
                    break;
                }
            }
        }
        Ok(())
    })
}

// A previously stable test can start alternating after attribution. Do not
// reuse a cached run as the second observation.
fn repeat(ctx: &mut EvalCtx<'_>, unit: &TestUnit, item: &Item, commit: &str) -> Result<Verdict> {
    let run = |ctx: &mut EvalCtx<'_>| -> Result<Verdict> {
        let outcome = ctx
            .eval_rerun(unit, item, commit, "judging", false)?
            .outcome;
        Ok(item.judge(&outcome))
    };
    let first = run(ctx)?;
    if first == Verdict::Unknown || run(ctx)? != first {
        return Ok(Verdict::Unknown);
    }
    Ok(first)
}

// A single-case command cannot reveal a different failure. Inspect the
// candidate's configured blocks, rechecking failing blocks on the baseline
// with the same commands. Isolated and full executions can fail differently.
fn check_other_cases(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    request: &Request,
    report: &mut Report,
) -> Result<()> {
    let outcome = ctx.eval(unit, &request.commit, "judging", false)?.outcome;
    if !finished(&outcome) {
        report.complete = false;
        return Ok(());
    }
    let failures = extract_items(&outcome);
    if failures.is_empty() {
        return Ok(());
    }
    let baseline = ctx.eval(unit, &request.base, "judging", false)?.outcome;
    if !finished(&baseline) {
        report.complete = false;
        return Ok(());
    }
    let previous: BTreeSet<_> = extract_items(&baseline).iter().map(Item::key).collect();
    for item in failures {
        let key = item.key();
        if unit.key == request.block
            && let Some(verdict) = report.verdicts.get_mut(&key)
        {
            *verdict = Verdict::Bad;
        }
        if !previous.contains(&key) {
            report.new.push(Finding {
                key,
                kind: item.kind_str(),
                name: item.display_name(&unit.key),
                path: item.path().map(str::to_string),
            });
        }
    }
    Ok(())
}

fn finished(outcome: &crate::runner::RunOutcome) -> bool {
    !outcome.timed_out && !outcome.not_run && outcome.report_error.is_none()
}
