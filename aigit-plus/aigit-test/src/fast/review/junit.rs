//! Compare each originally failing JUnit case with local main evidence.

use super::{environment, item_origin_path, load_origin, owner, save_origin, select};
use crate::bisect::{
    BisectOpts, BisectResult, EvalCtx, ItemProbe, MAX_ITEMS_PER_ROUND, UnitProbe, bisect_item,
    merge_detached, outcome_label,
};
use crate::config::{Config, TestUnit};
use crate::evidence::Evidence;
use crate::git::Repo;
use crate::item::{Item, Verdict};
use crate::state::{FailureRow, StateDb};
use crate::{Result, worker};
use aigit_plugin_kit::diagnostics::review::{Reply, Request, Retry, TestOrigin};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

pub(super) fn review(repo: &Repo, config: &Config, request: &Request) -> Result<Reply> {
    let keys: BTreeSet<_> = request
        .tests
        .iter()
        .map(|test| (&test.class, &test.name))
        .collect();
    if keys.len() != request.tests.len()
        || keys.iter().any(|(_, name)| name.is_empty())
        || request.system.os != std::env::consts::OS
        || request.system.arch != std::env::consts::ARCH
    {
        return Ok(Reply::default());
    }
    let units = config.units();
    let Some(unit) = select(request, units.iter().filter(|unit| !unit.report.is_empty())) else {
        return Ok(Reply::default());
    };
    let reply = worker::fast_round(repo, |fast, db, mut loaded, main| {
        if loaded.fingerprint != request.definition || !repo.is_ancestor(&request.base, main)? {
            return Ok(Reply::default());
        }
        let facts = Published::read(repo, &loaded, unit, main)?;
        loaded.dir = fast.state_dir.join("work");
        let mut ctx = EvalCtx::new(fast, db, &loaded, main);
        ctx.fast_environment = Some(environment::fingerprint(&loaded));
        compare(&mut ctx, unit, request, &facts)
    })?;
    if let Some(main) = &reply.main
        && (repo.main_commit()?.as_ref() != Some(main)
            || Config::load(repo)?.fingerprint != request.definition)
    {
        return Ok(Reply::default());
    }
    Ok(reply)
}

#[derive(Default)]
struct Published {
    rows: BTreeMap<String, FailureRow>,
    current: bool,
    passed: bool,
}

impl Published {
    fn read(repo: &Repo, config: &Config, unit: &TestUnit, main: &str) -> Result<Self> {
        let Some(db) = StateDb::open_if_exists(&repo.state_dir)? else {
            return Ok(Self::default());
        };
        // The unit definition, result commit and rows must come from one round.
        let _snapshot = db.conn().unchecked_transaction()?;
        let evidence = Evidence::load(&db, config)?;
        if evidence.missing(&unit.key) {
            return Ok(Self::default());
        }
        let block = db.get_block(&unit.key)?;
        let current = block
            .as_ref()
            .is_some_and(|record| !record.timed_out && evidence.block_stands_on(record, main));
        let passed = current
            && block.as_ref().is_some_and(|record| {
                record.state == "ok"
                    && record.last_passed_commit.is_some()
                    && record.last_passed_commit == record.last_tested_commit
            });
        let rows = db
            .list_block_failures(&unit.key)?
            .into_iter()
            .filter(|row| row.source == "full")
            .map(|row| (row.item_key.clone(), row))
            .collect();
        Ok(Self {
            rows,
            current,
            passed,
        })
    }
}

fn compare(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    request: &Request,
    facts: &Published,
) -> Result<Reply> {
    let main = ctx.target_commit.clone();
    let can_probe = unit.rerun.is_some() && request.tests.len() <= MAX_ITEMS_PER_ROUND;
    let mut reply = Reply {
        main: Some(main.clone()),
        ..Reply::default()
    };
    let mut in_baseline = BTreeMap::new();
    let mut owners: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut fixed = Vec::new();
    for test in &request.tests {
        let item = Item::Test {
            class: test.class.clone(),
            name: test.name.clone(),
            file: test.file.clone(),
        };
        let row = facts.rows.get(&item.key());
        if row.is_some_and(|r| r.state == "flaky") || (facts.passed && main == request.base) {
            continue;
        }
        let published_origin = row
            .filter(|r| r.state == "failing")
            .and_then(|r| r.culprit_commit.as_deref());
        let known_origin = if let Some(commit) = published_origin {
            let in_baseline = match in_baseline.entry(commit) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => *entry.insert(ctx.repo.is_ancestor(commit, &request.base)?),
            };
            in_baseline.then_some(commit)
        } else {
            None
        };
        let culprit = if let Some(commit) = known_origin {
            commit.to_owned()
        } else if can_probe && let Some(commit) = inspect_base(ctx, unit, &item, &request.base)? {
            commit
        } else {
            continue;
        };
        let still_failing = if facts.passed {
            false
        } else if main == request.base
            || (row.is_some_and(|r| r.state == "failing") && (facts.current || !can_probe))
        {
            true
        } else if can_probe {
            let outcome = ctx
                .eval_rerun(unit, &item, &main, "reviewing", true)?
                .outcome;
            match item.judge(&outcome) {
                Verdict::Bad => true,
                Verdict::Good => false,
                Verdict::Unknown => continue,
            }
        } else {
            continue;
        };
        let dir = match owners.entry(culprit.clone()) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => entry.insert(owner(ctx.repo, &culprit)?).clone(),
        };
        reply.tests.push(TestOrigin {
            test: test.clone(),
            dir,
            commit: culprit,
            fixed: !still_failing,
        });
        if !still_failing {
            fixed.push(item);
        }
    }
    if can_probe && !fixed.is_empty() && reply.tests.len() == request.tests.len() {
        reply.retry = Some(retry(ctx, unit, request, &main, &fixed)?);
    }
    Ok(reply)
}

fn inspect_base(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    item: &Item,
    base: &str,
) -> Result<Option<String>> {
    let path = item_origin_path(ctx, unit, base, &item.key())?;
    if let Some(cached) = load_origin(&path)? {
        return Ok(cached);
    }
    let mut probe = UnitProbe { ctx, unit };
    match probe.eval(item, base, "reviewing", true)?.verdict {
        Verdict::Bad => (),
        Verdict::Good => {
            save_origin(&path, None)?;
            return Ok(None);
        }
        Verdict::Unknown => return Ok(None),
    }
    match bisect_item(
        &mut probe,
        item,
        base,
        BisectOpts {
            check_latest_main: false,
            ..BisectOpts::default()
        },
    )? {
        BisectResult::Culprit { commit, .. } => {
            save_origin(&path, Some(&commit))?;
            Ok(Some(commit))
        }
        BisectResult::Flaky => {
            save_origin(&path, None)?;
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn retry(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    request: &Request,
    main: &str,
    tests: &[Item],
) -> Result<Retry> {
    let mut retry = Retry {
        version: request.version.clone(),
        main: main.to_owned(),
        state: "conflict".into(),
        exit_code: None,
        log: None,
    };
    let tree = ctx.repo.tree_of(&request.version)?;
    let Some(candidate) = merge_detached(
        ctx.repo,
        &request.base,
        &tree,
        main,
        main,
        "aigit-test: isolated retry",
    )?
    else {
        return Ok(retry);
    };
    retry.state = "pass".into();
    for item in tests {
        let outcome = ctx
            .eval_rerun(unit, item, &candidate, "retry", false)?
            .outcome;
        if !outcome.passed || item.judge(&outcome) != Verdict::Good {
            retry.state = if outcome.passed {
                "fail"
            } else {
                outcome_label(&outcome)
            }
            .into();
            break;
        }
    }
    Ok(retry)
}
