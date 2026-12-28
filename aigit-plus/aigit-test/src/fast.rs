//! Compile on a separate checkout while the slow worker is busy. A result is
//! usable only at the exact main and configuration where it was observed.
use crate::bisect::{BisectResult, EvalCtx, bisect_unit};
use crate::config::{Config, Mode, TestUnit};
use crate::git::{Repo, short_id, trailers};
use crate::state::{StateDb, WorkerLock};
use crate::{Result, notify, worker};
use aigit_plugin_kit::diagnostics::{Check, Results, definition};
use aigit_plugin_kit::fsutil::write_private_atomic;
use std::fs;

pub fn wake(repo: &Repo, config: &Config, refresh: bool) -> Result<()> {
    let dir = repo.state_dir.join("fast");
    if !dir.join("results.json").exists()
        && (config.fast_commands.is_empty() || config.receives() || config.mode == Mode::Off)
    {
        return Ok(());
    }
    if refresh && dir.join("results.json").exists() {
        let previous = previous(&dir)?;
        if repo.main_commit()?.as_deref() == Some(&previous.main)
            && previous.definition == config.fingerprint
            && previous
                .checks
                .iter()
                .all(|c| c.notified || address(c).is_none())
        {
            return Ok(());
        }
    }
    if !crate::state::is_worker_locked(&dir)? {
        worker::spawn_background(repo, &dir, "_fast")?;
    }
    Ok(())
}

fn configured(repo: &Repo) -> Result<(Config, Vec<TestUnit>)> {
    let mut config = Config::load(repo)?;
    config.dir = repo.state_dir.join("work");
    config.read_set = false;
    config.auto_blocks = false;
    config.report.clear();
    config.cmd = None;
    let mut blocks = std::collections::BTreeMap::new();
    if config.mode != Mode::Off && !config.receives() {
        for (key, value) in &config.fast_commands {
            let cmd = value.trim().to_owned();
            if cmd.is_empty() {
                continue;
            }
            if let Some(name) = key.strip_prefix("block:") {
                let Some(mut block) = config.blocks.get(name).cloned() else {
                    return crate::err("config", format!("快速检查找不到测试块 {name}"));
                };
                block.cmd = cmd;
                block.report.clear();
                block.merge = None;
                blocks.insert(name.to_string(), block);
            } else {
                config.cmd = Some(cmd);
            }
        }
    }
    config.blocks = blocks;
    let units = config.units();
    Ok((config, units))
}

pub(crate) fn previous(dir: &std::path::Path) -> Result<Results> {
    match fs::read(dir.join("results.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Results::default()),
        Err(e) => Err(e.into()),
    }
}

pub fn run(repo: &Repo) -> Result<()> {
    let mut repo = repo.clone();
    repo.state_dir.push("fast");
    fs::create_dir_all(&repo.state_dir)?;
    loop {
        let Some(lock) = WorkerLock::try_acquire(&repo.state_dir)? else {
            return Ok(());
        };
        let Some(main) = repo.main_commit()? else {
            return Ok(());
        };
        let old = previous(&repo.state_dir)?;
        let (config, units) = configured(&repo)?;
        let fingerprint = config.fingerprint.clone();
        let db = StateDb::open(&repo.state_dir)?;
        worker::cleanup_stale_running(&db, &repo)?;
        let result = inspect(&repo, &db, &config, &units, &old, &main, &fingerprint);
        db.clear_finished()?;
        let mut next = result?;
        if repo.main_commit()?.as_deref() != Some(&main)
            || definition(&repo.common_dir)? != fingerprint
        {
            continue;
        }
        let path = repo.state_dir.join("results.json");
        // Clear obsolete keys first. Persist new keys before sending, so a
        // restarted worker can retry or withdraw them even after a crash.
        for check in &old.checks {
            if let Some((dir, key)) = address(check)
                && !next.checks.iter().any(|c| address(c) == address(check))
            {
                notify::clear_key(&repo, dir, &key);
            }
        }
        if next.checks.is_empty() {
            if path.exists() {
                fs::remove_file(path)?;
            }
        } else {
            write_private_atomic(&path, &serde_json::to_vec(&next)?, false, false)?;
            if reconcile(&repo, &config, &old, &mut next)? {
                write_private_atomic(&path, &serde_json::to_vec(&next)?, false, false)?;
            }
        }
        drop(lock);
        // A new event may have coalesced with this worker before it released the lock.
        if repo.main_commit()?.as_deref() == Some(&main)
            && definition(&repo.common_dir)? == fingerprint
        {
            return Ok(());
        }
    }
}

fn inspect(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    units: &[TestUnit],
    old: &Results,
    main: &str,
    fingerprint: &str,
) -> Result<Results> {
    let mut next = Results {
        main: main.into(),
        definition: fingerprint.into(),
        checks: Vec::new(),
    };
    if old.main == main && old.definition == fingerprint {
        return Ok(old.clone());
    }
    for check in &old.checks {
        if let Some((dir, key)) = address(check) {
            notify::mark_checking(repo, dir, &key);
        }
    }
    let mut ctx = EvalCtx::new(repo, db, config, main);
    ctx.fast = true;
    for unit in units {
        let before = old
            .checks
            .iter()
            .find(|c| old.definition == fingerprint && c.block == unit.key);
        let outcome = ctx.eval(unit, main, "compiling", false)?.outcome;
        let mut check = Check {
            block: unit.key.clone(),
            command: unit.cmd.clone(),
            passed: outcome.passed,
            diagnostics: outcome.diagnostics,
            ..Check::default()
        };
        if !check.passed && !outcome.timed_out {
            if let Some(prev) = before.filter(|c| !c.passed) {
                if !check.diagnostics.is_empty()
                    && prev.diagnostics == check.diagnostics
                    && repo.is_ancestor(&old.main, main)?
                {
                    check.culprit = prev.culprit.clone();
                }
            } else {
                let good = match before {
                    Some(_) => Some(old.main.clone()),
                    None => repo.commit(&format!("{main}^1"))?,
                };
                if let Some(good) = good
                    && let BisectResult::Culprit { commit, outcome } =
                        bisect_unit(&mut ctx, unit, &good, main)?
                    && !outcome.timed_out
                    && outcome.diagnostics == check.diagnostics
                {
                    check.culprit = Some(commit);
                }
            }
        }
        if let Some(commit) = &check.culprit
            && let Some(change) = trailers(&repo.commit_message(commit)?, "Aigit-Change").pop()
        {
            check.dir = notify::dir_of(repo, &change).ok();
        }
        next.checks.push(check);
    }
    Ok(next)
}

fn address(check: &Check) -> Option<(&str, String)> {
    let dir = check.dir.as_deref()?;
    let commit = check.culprit.as_ref()?;
    Some((dir, format!("aigit-test-fast:{}:{commit}", check.block)))
}

fn reconcile(repo: &Repo, config: &Config, old: &Results, next: &mut Results) -> Result<bool> {
    let mut changed = false;
    for check in &mut next.checks {
        let Some((dir, key)) = address(check) else {
            continue;
        };
        if check.notified && next.main == old.main {
            continue;
        }
        let commit = check.culprit.as_deref().unwrap();
        if old
            .checks
            .iter()
            .any(|c| c.notified && address(c) == address(check))
            && notify::confirm_tell(repo, dir, &key, &next.main)
        {
            check.notified = true;
            changed = true;
            continue;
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
        check.notified = notify::send_tell(repo, dir, &key, &text, &paths, &next.main).is_ok();
        changed |= check.notified;
    }
    Ok(changed)
}
