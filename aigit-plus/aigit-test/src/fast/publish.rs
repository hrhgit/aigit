//! Per-block fast compile publication and trunk-advance loop.
//!
//! Each block is inspected and saved independently (to `fast/results.json` and
//! `test/state.db`'s `failures` table with `source = "fast"`), then reconciled
//! through the unified `deliver::reconcile_tells` under `tells.lock`. When
//! trunk advances during a round, findings and culprits are saved and anchored
//! on the observed main before immediately looping onto the newer main.

use super::{
    FastProbe, Snapshot, configured, environment, item_origin_path, load_origin, main_repo,
    observe, save_origin, snapshot,
};
use crate::Result;
use crate::bisect::{BisectOpts, BisectResult, EvalCtx, MAX_ITEMS_PER_ROUND, bisect_item};
use crate::config::{Config, TestUnit};
use crate::deliver;
use crate::git::Repo;
use crate::item::{Item, extract_items};
use crate::notify;
use crate::state::{FailureRow, StateDb, earliest_culprit};
use aigit_plugin_kit::diagnostics::{Check, Results, definition};
use aigit_plugin_kit::fsutil::write_private_atomic;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

pub(super) fn publish_latest(
    repo: &Repo,
    db: &StateDb,
    initial_config: Config,
    initial_main: &str,
) -> Result<()> {
    let outer_repo = main_repo(repo);
    let mut current_main = initial_main.to_string();
    let mut current_config = initial_config;
    // Track each block's actual last-observed main across iterations in case
    // one block errored on an earlier pass while other blocks advanced.
    let mut block_mains: BTreeMap<String, String> = BTreeMap::new();

    loop {
        let last = snapshot(&repo.state_dir)?;
        let old = last.results.clone();
        let fingerprint = current_config.fingerprint.clone();
        let (fast_cfg, units) = configured(repo, current_config.clone())?;
        let inputs = environment::Inputs::round(&fast_cfg, &fast_cfg.dir)?;
        let environment = inputs.snapshot();
        let same_env = last.environment == environment;
        let same_def = old.definition == fingerprint;
        let prior_checks: BTreeMap<String, Check> = if same_env && same_def {
            old.checks
                .iter()
                .map(|c| (c.block.clone(), c.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        if same_env && same_def && !old.main.is_empty() {
            for check in &old.checks {
                block_mains
                    .entry(check.block.clone())
                    .or_insert_with(|| old.main.clone());
            }
        }

        let path = repo.state_dir.join("results.json");
        if units.is_empty() {
            clear_removed_fast_failures(
                &outer_repo,
                &current_config,
                &BTreeSet::new(),
                &current_main,
            )?;
            if path.exists() {
                fs::remove_file(&path)?;
            }
            if !advance_if_moved(repo, &mut current_main, &mut current_config, &fingerprint)? {
                return Ok(());
            }
            continue;
        }

        let active_keys: BTreeSet<String> = units.iter().map(|u| u.key.clone()).collect();
        clear_removed_fast_failures(&outer_repo, &current_config, &active_keys, &current_main)?;

        let mut saved = Snapshot {
            results: Results {
                main: current_main.clone(),
                definition: fingerprint.clone(),
                checks: old
                    .checks
                    .iter()
                    .filter(|c| same_env && same_def && active_keys.contains(&c.block))
                    .cloned()
                    .collect(),
            },
            environment: environment.clone(),
        };

        let main_changed = old.main != current_main || !same_def || !same_env;
        if main_changed && outer_repo.state_dir.join("state.db").is_file() {
            let main_db = StateDb::open(&outer_repo.state_dir)?;
            deliver::mark_checking(&outer_repo, &main_db)?;
        }

        let mut ctx = EvalCtx::new(repo, db, &fast_cfg, &current_main);

        for unit in &units {
            inputs.select(&mut ctx, unit);
            let before = prior_checks.get(&unit.key);
            let before_main = block_mains
                .get(&unit.key)
                .cloned()
                .unwrap_or_else(|| old.main.clone());
            let has_pending = StateDb::open_if_exists(&outer_repo.state_dir)?
                .map(|mdb| mdb.has_pending_failures(&unit.key))
                .transpose()?
                .unwrap_or(false);
            if !main_changed
                && !has_pending
                && before_main == current_main
                && before.is_some_and(|c| c.notified || c.culprit.is_none())
            {
                continue;
            }
            let existing_rows = load_existing_fast_rows(&outer_repo, &unit.key)?;
            let inspected = match inspect_one_unit(
                &mut ctx,
                unit,
                before,
                &before_main,
                &current_main,
                &existing_rows,
            ) {
                Ok(Some(res)) => res,
                Ok(None) => continue,
                Err(err) => {
                    eprintln!("aigit-test：快速检查块 {} 出错：{}", unit.name, err.message);
                    continue;
                }
            };
            let mut check = inspected.check;
            let rows = inspected.rows;

            // Persist `results.json` for this block immediately, then write `failures`
            // and reconcile tells under `tells.lock` without holding any SQLite tx.
            upsert_check(&mut saved.results.checks, check.clone());
            saved.results.main = current_main.clone();
            write_private_atomic(&path, &serde_json::to_vec(&saved)?, false, false)?;
            block_mains.insert(unit.key.clone(), current_main.clone());

            let should_touch_main_db =
                !rows.is_empty() || outer_repo.state_dir.join("state.db").is_file();
            if should_touch_main_db {
                let main_db = StateDb::open(&outer_repo.state_dir)?;
                main_db.replace_source_failures(&outer_repo, "fast", &unit.key, &rows)?;
                let unverified = crate::evidence::unverified(&main_db)?;
                deliver::reconcile_tells(
                    &outer_repo,
                    &main_db,
                    &current_config,
                    &current_main,
                    &unverified,
                )?;
                let notified = crate::repair::enabled(&outer_repo, &current_config)?
                    || is_notified_for(&main_db, &unit.key, check.culprit.as_deref())?;
                if check.notified != notified {
                    check.notified = notified;
                    upsert_check(&mut saved.results.checks, check);
                    write_private_atomic(&path, &serde_json::to_vec(&saved)?, false, false)?;
                }
            }
        }

        if !advance_if_moved(repo, &mut current_main, &mut current_config, &fingerprint)? {
            return Ok(());
        }
    }
}

fn load_existing_fast_rows(
    outer_repo: &Repo,
    block_key: &str,
) -> Result<BTreeMap<String, FailureRow>> {
    let mut map = BTreeMap::new();
    let Some(main_db) = StateDb::open_if_exists(&outer_repo.state_dir)? else {
        return Ok(map);
    };
    for row in main_db.list_block_failures(block_key)? {
        let replace = match map.get(&row.item_key) {
            None => true,
            Some(cur) => {
                (!cur.searched && row.searched)
                    || (cur.culprit_commit.is_none() && row.culprit_commit.is_some())
                    || (cur.source != "fast" && row.source == "fast" && row.searched)
            }
        };
        if replace {
            map.insert(row.item_key.clone(), row);
        }
    }
    Ok(map)
}

fn clear_removed_fast_failures(
    outer_repo: &Repo,
    config: &Config,
    active_keys: &BTreeSet<String>,
    main: &str,
) -> Result<()> {
    if !outer_repo.state_dir.join("state.db").is_file() {
        return Ok(());
    }
    let main_db = StateDb::open(&outer_repo.state_dir)?;
    let stale_blocks: BTreeSet<String> = main_db
        .list_failures()?
        .into_iter()
        .filter(|r| r.source == "fast" && !active_keys.contains(&r.block_key))
        .map(|r| r.block_key)
        .collect();
    let stale_tells = deliver::has_tells_work(&main_db, config, main, false)?;
    if stale_blocks.is_empty() && !stale_tells {
        return Ok(());
    }
    for key in &stale_blocks {
        main_db.replace_source_failures(outer_repo, "fast", key, &[])?;
    }
    let unverified = crate::evidence::unverified(&main_db)?;
    deliver::reconcile_tells(outer_repo, &main_db, config, main, &unverified)?;
    Ok(())
}

fn is_notified_for(db: &StateDb, block_key: &str, culprit: Option<&str>) -> Result<bool> {
    let Some(culprit) = culprit else {
        return Ok(false);
    };
    let key = notify::failure_key(block_key, culprit);
    Ok(db.list_tells()?.iter().any(|t| t.tell_key == key))
}

fn advance_if_moved(
    repo: &Repo,
    current_main: &mut String,
    current_config: &mut Config,
    fingerprint: &str,
) -> Result<bool> {
    let Some(latest_main) = repo.main_commit()? else {
        return Ok(false);
    };
    let latest_def = definition(&repo.common_dir)?;
    if latest_main == *current_main && latest_def == fingerprint {
        return Ok(false);
    }
    *current_main = latest_main;
    *current_config = Config::load(repo)?;
    Ok(true)
}

fn upsert_check(checks: &mut Vec<Check>, check: Check) {
    if let Some(existing) = checks.iter_mut().find(|c| c.block == check.block) {
        *existing = check;
    } else {
        checks.push(check);
    }
}

struct InspectedUnit {
    check: Check,
    rows: Vec<FailureRow>,
}

fn inspect_one_unit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    before: Option<&Check>,
    before_main: &str,
    main: &str,
    existing_rows: &BTreeMap<String, FailureRow>,
) -> Result<Option<InspectedUnit>> {
    let repo = ctx.repo;
    let observation = observe(ctx, unit, main)?;
    if observation.not_run {
        return Ok(None);
    }
    let outcome = observation.clone().into_run_outcome();
    let mut check = observation.check;
    if check.passed {
        return Ok(Some(InspectedUnit {
            check,
            rows: Vec::new(),
        }));
    }
    let now = crate::now();
    if observation.timed_out {
        return Ok(Some(InspectedUnit {
            check,
            rows: vec![FailureRow {
                source: "fast".to_string(),
                block_key: unit.key.clone(),
                item_key: Item::Block.key(),
                item: Item::Block,
                state: "failing".to_string(),
                since_commit: main.to_string(),
                last_good_commit: None,
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            }],
        }));
    }

    let items = extract_items(&outcome);
    let old_is_ancestor = !before_main.is_empty() && repo.is_ancestor(before_main, main)?;
    let mut rows = Vec::with_capacity(items.len());
    let mut searched_this_round = 0usize;

    for item in items {
        let item_key = item.key();
        if let Some(prev) = existing_rows.get(&item_key)
            && prev.searched
            && matches!(prev.state.as_str(), "failing" | "unresolved")
            && prev
                .culprit_commit
                .as_deref()
                .is_none_or(|c| repo.is_ancestor(c, main).unwrap_or(false))
        {
            let mut kept = prev.clone();
            kept.source = "fast".to_string();
            kept.item = item;
            kept.updated_at = now;
            if let Some(c) = kept.culprit_commit.as_deref() {
                let owner = deliver::resolve_culprit_owner(repo, c);
                kept.culprit_change = owner.change;
                kept.culprit_dir = owner.dir;
                kept.culprit_external = owner.external;
                let origin = item_origin_path(ctx, unit, main, &item_key)?;
                save_origin(&origin, Some(c))?;
            }
            rows.push(kept);
            continue;
        }

        let mut cached_origin: Option<String> = None;
        if let Some(prev) = before.filter(|c| !c.passed)
            && old_is_ancestor
            && prev_contains_item(prev, &item)
        {
            let old_path = item_origin_path(ctx, unit, before_main, &item_key)?;
            if let Some(Some(c)) = load_origin(&old_path)? {
                cached_origin = Some(c);
            }
        }
        if let Some(commit) = cached_origin {
            let owner = deliver::resolve_culprit_owner(repo, &commit);
            let origin = item_origin_path(ctx, unit, main, &item_key)?;
            save_origin(&origin, Some(&commit))?;
            rows.push(FailureRow {
                source: "fast".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "failing".to_string(),
                since_commit: commit.clone(),
                last_good_commit: None,
                culprit_commit: Some(commit),
                culprit_change: owner.change,
                culprit_dir: owner.dir,
                culprit_external: owner.external,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            });
            continue;
        }

        if searched_this_round >= MAX_ITEMS_PER_ROUND {
            rows.push(FailureRow {
                source: "fast".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "pending".to_string(),
                since_commit: main.to_string(),
                last_good_commit: before
                    .filter(|b| b.passed && old_is_ancestor)
                    .map(|_| before_main.to_string()),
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
        let hint = before
            .filter(|_| old_is_ancestor && before_main != main)
            .map(|_| before_main);
        let floor = before
            .filter(|b| b.passed && old_is_ancestor && before_main != main)
            .map(|_| before_main);
        let mut probe = FastProbe { ctx, unit };
        let res = bisect_item(
            &mut probe,
            &item,
            main,
            BisectOpts {
                hint_good: hint,
                hint_confirmed_good: floor.is_some(),
                floor_good: floor,
                require_baseline: false,
                check_latest_main: true,
                ..BisectOpts::default()
            },
        )?;
        let row = match res {
            BisectResult::Culprit {
                commit, last_good, ..
            } => {
                let origin = item_origin_path(ctx, unit, main, &item_key)?;
                save_origin(&origin, Some(&commit))?;
                let owner = deliver::resolve_culprit_owner(repo, &commit);
                FailureRow {
                    source: "fast".to_string(),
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
                source: "fast".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "unresolved".to_string(),
                since_commit: main.to_string(),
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
                source: "fast".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "flaky".to_string(),
                since_commit: main.to_string(),
                last_good_commit: floor.map(str::to_string),
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            },
            BisectResult::HistoryRewritten | BisectResult::FixedOnLatest => FailureRow {
                source: "fast".to_string(),
                block_key: unit.key.clone(),
                item_key,
                item,
                state: "failing".to_string(),
                since_commit: main.to_string(),
                last_good_commit: floor.map(str::to_string),
                culprit_commit: None,
                culprit_change: None,
                culprit_dir: None,
                culprit_external: false,
                candidates: Vec::new(),
                searched: true,
                updated_at: now,
            },
        };
        rows.push(row);
    }

    if let Some(first) = earliest_culprit(Some(repo), &rows) {
        check.culprit = first.culprit_commit.clone();
        check.dir = first.culprit_dir.clone();
    }
    Ok(Some(InspectedUnit { check, rows }))
}

fn prev_contains_item(prev: &Check, item: &Item) -> bool {
    match item {
        Item::Compile { .. } => prev
            .diagnostics
            .iter()
            .any(|d| Item::from_diagnostic(d) == *item),
        Item::Block => prev.diagnostics.is_empty(),
        Item::Test { .. } => false,
    }
}
