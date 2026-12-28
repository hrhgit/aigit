//! Per-block fast compile publication and trunk-advance loop.
//!
//! Each block is inspected, persisted, and notified independently so an error
//! in one block never drops another block's result. When trunk advances during
//! a round, findings and culprits are saved and anchored on the observed main
//! before immediately starting the next pass on the newer main, reusing known
//! item culprits without re-bisecting.

use super::{
    FastProbe, Snapshot, configured, environment, item_origin_path, load_origin, observe,
    save_origin, snapshot,
};
use crate::Result;
use crate::bisect::{BisectOpts, BisectResult, EvalCtx, MAX_ITEMS_PER_ROUND, bisect_item};
use crate::config::{Config, TestUnit};
use crate::git::{Repo, short_id, trailers};
use crate::item::{Item, extract_items};
use crate::notify;
use crate::state::StateDb;
use aigit_plugin_kit::diagnostics::{Check, Results, definition};
use aigit_plugin_kit::fsutil::write_private_atomic;
use std::collections::BTreeMap;
use std::fs;

pub(super) fn publish_latest(
    repo: &Repo,
    db: &StateDb,
    initial_config: Config,
    initial_main: &str,
) -> Result<()> {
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
        let environment = environment::fingerprint(&fast_cfg);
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
            for check in &old.checks {
                if let Some((dir, key)) = address(check) {
                    notify::clear_key(repo, dir, &key);
                }
            }
            if path.exists() {
                fs::remove_file(&path)?;
            }
            if !advance_if_moved(repo, &mut current_main, &mut current_config, &fingerprint)? {
                return Ok(());
            }
            continue;
        }

        // Clear keys for blocks removed from fast config.
        let active_keys: std::collections::BTreeSet<&str> =
            units.iter().map(|u| u.key.as_str()).collect();
        for check in &old.checks {
            if !active_keys.contains(check.block.as_str())
                && let Some((dir, key)) = address(check)
            {
                notify::clear_key(repo, dir, &key);
            }
        }

        let mut saved = Snapshot {
            results: Results {
                main: current_main.clone(),
                definition: fingerprint.clone(),
                checks: old
                    .checks
                    .iter()
                    .filter(|c| same_env && same_def && active_keys.contains(c.block.as_str()))
                    .cloned()
                    .collect(),
            },
            environment: environment.clone(),
        };

        let main_changed = old.main != current_main || !same_def || !same_env;
        if main_changed {
            for check in &old.checks {
                if let Some((dir, key)) = address(check) {
                    notify::mark_checking(repo, dir, &key);
                }
            }
        }

        let mut ctx = EvalCtx::new(repo, db, &fast_cfg, &current_main);
        ctx.fast_environment = Some(environment.clone());

        for unit in &units {
            let before = prior_checks.get(&unit.key);
            let before_main = block_mains
                .get(&unit.key)
                .cloned()
                .unwrap_or_else(|| old.main.clone());
            if !main_changed
                && before.is_some_and(|c| c.notified || address(c).is_none())
                && before_main == current_main
            {
                continue;
            }
            let mut check =
                match inspect_one_unit(&mut ctx, unit, before, &before_main, &current_main) {
                    Ok(Some(check)) => check,
                    Ok(None) => continue,
                    Err(err) => {
                        eprintln!("aigit-test：快速检查块 {} 出错：{}", unit.name, err.message);
                        continue;
                    }
                };
            // Clear obsolete key for this block if its culprit/dir changed or passed.
            if let Some(prev) = before
                && let Some((dir, key)) = address(prev)
                && address(&check) != address(prev)
            {
                notify::clear_key(repo, dir, &key);
            }
            // Persist this block's result immediately so another block's failure
            // or a later trunk advance cannot drop it.
            upsert_check(&mut saved.results.checks, check.clone());
            saved.results.main = current_main.clone();
            write_private_atomic(&path, &serde_json::to_vec(&saved)?, false, false)?;
            block_mains.insert(unit.key.clone(), current_main.clone());

            // Anchor notifications on the exact main just observed (`tell --main`).
            if reconcile_check(
                repo,
                &fast_cfg,
                before,
                &before_main,
                &current_main,
                &mut check,
            )? {
                upsert_check(&mut saved.results.checks, check);
                write_private_atomic(&path, &serde_json::to_vec(&saved)?, false, false)?;
            }
        }

        if !advance_if_moved(repo, &mut current_main, &mut current_config, &fingerprint)? {
            return Ok(());
        }
    }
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

fn inspect_one_unit(
    ctx: &mut EvalCtx<'_>,
    unit: &TestUnit,
    before: Option<&Check>,
    before_main: &str,
    main: &str,
) -> Result<Option<Check>> {
    let repo = ctx.repo;
    let observation = observe(ctx, unit, main)?;
    if observation.not_run {
        return Ok(before.cloned());
    }
    let outcome = observation.clone().into_run_outcome();
    let mut check = observation.check;
    if !check.passed && !observation.timed_out {
        let items = extract_items(&outcome);
        let old_is_ancestor = !before_main.is_empty() && repo.is_ancestor(before_main, main)?;
        let mut found_culprit: Option<String> = None;
        for item in items.iter().take(MAX_ITEMS_PER_ROUND) {
            let mut item_culprit: Option<String> = None;
            if let Some(prev) = before.filter(|c| !c.passed)
                && old_is_ancestor
                && prev_contains_item(prev, item)
            {
                let old_path = item_origin_path(ctx, unit, before_main, &item.key())?;
                if let Some(cached_origin) = load_origin(&old_path)? {
                    item_culprit = cached_origin;
                } else if prev.culprit.is_some() {
                    item_culprit = prev.culprit.clone();
                }
            }
            if item_culprit.is_none() {
                let hint = before
                    .filter(|_| old_is_ancestor && before_main != main)
                    .map(|_| before_main);
                let floor = before
                    .filter(|b| b.passed && old_is_ancestor && before_main != main)
                    .map(|_| before_main);
                let mut probe = FastProbe { ctx, unit };
                if let BisectResult::Culprit { commit, .. } = bisect_item(
                    &mut probe,
                    item,
                    main,
                    BisectOpts {
                        hint_good: hint,
                        hint_confirmed_good: floor.is_some(),
                        floor_good: floor,
                        require_baseline: false,
                        check_latest_main: true,
                        ..BisectOpts::default()
                    },
                )? {
                    item_culprit = Some(commit);
                }
            }
            if let Some(commit) = item_culprit {
                let origin = item_origin_path(ctx, unit, main, &item.key())?;
                save_origin(&origin, Some(&commit))?;
                if found_culprit.is_none() {
                    found_culprit = Some(commit);
                }
            }
        }
        check.culprit = found_culprit;
    }
    if let Some(commit) = &check.culprit
        && let Some(change) = trailers(&repo.commit_message(commit)?, "Aigit-Change").pop()
    {
        check.dir = notify::dir_of(repo, &change).ok();
    }
    Ok(Some(check))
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

pub(super) fn address(check: &Check) -> Option<(&str, String)> {
    let dir = check.dir.as_deref()?;
    let commit = check.culprit.as_ref()?;
    Some((dir, format!("aigit-test-fast:{}:{commit}", check.block)))
}

fn reconcile_check(
    repo: &Repo,
    config: &Config,
    before: Option<&Check>,
    before_main: &str,
    main: &str,
    check: &mut Check,
) -> Result<bool> {
    let Some((dir, key)) = address(check) else {
        return Ok(false);
    };
    if check.notified && before_main == main {
        return Ok(false);
    }
    let commit = check.culprit.as_deref().unwrap();
    if before.is_some_and(|c| c.notified && address(c) == address(check))
        && notify::confirm_tell(repo, dir, &key, main)
    {
        check.notified = true;
        return Ok(true);
    }
    let mut paths = repo.commit_paths(commit)?;
    crate::deliver::narrow_to_block(config, &check.block, &mut paths);
    let mut text = format!(
        "落地 {} 后快速编译失败，请检查 {}。",
        short_id(commit),
        check.command
    );
    for error in &check.diagnostics {
        text.push_str(&format!("\n{} {}", error.path, error.code));
    }
    check.notified = notify::send_tell(repo, dir, &key, &text, &paths, main).is_ok();
    Ok(check.notified)
}
