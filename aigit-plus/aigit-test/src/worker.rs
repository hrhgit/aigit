//! Event wakeup (`on-event`), detached background worker loop (`_worker`),
//! and foreground `run [--all]` entrypoint.

use crate::config::{Config, Mode};
use crate::deliver;
use crate::engine::{self, RunOpts, RunReport};
use crate::evidence;
use crate::git::Repo;
use crate::round_commit;
use crate::state::{StateDb, WorkerLock, is_worker_locked};
use crate::{Result, err, platform};
use serde_json::Value;
use std::io::Read;

pub const SUBSCRIBED_EVENTS: &[&str] = &["landed", "main_advanced", "reverted"];

/// Handle `aigit-test on-event`: read JSONL events from stdin, ensure a detached
/// background worker is running on `landed` / `main_advanced` / `reverted`, and exit 0 promptly.
pub fn handle_on_event(repo: &Repo) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let moved = input.lines().any(|line| {
        let event = serde_json::from_str::<Value>(line.trim()).unwrap_or_default();
        event["kind"]
            .as_str()
            .is_some_and(|kind| SUBSCRIBED_EVENTS.contains(&kind))
    });
    if !moved {
        return Ok(());
    }
    wake(repo, false)
}

pub fn tick(repo: &Repo) -> Result<()> {
    crate::remote::tick(repo)?;
    wake(repo, true)
}

fn wake(repo: &Repo, refresh: bool) -> Result<()> {
    match Config::load(repo) {
        Err(e) => aigit_plugin_kit::warn!(code = e.code, "aigit-test: {}", e.message),
        Ok(config) => {
            if refresh {
                crate::repair::wake(repo, &config)?;
            }
            if let Err(err) = crate::fast::wake(repo, &config, refresh) {
                aigit_plugin_kit::warn!(code = err.code, "aigit-test：快速检查未启动：{err}");
            }
            if config.is_active()
                && !is_worker_locked(&repo.state_dir)?
                && if refresh {
                    untested_commit_readonly(repo, true)?.is_some()
                } else {
                    !config.receives()
                }
            {
                spawn_worker(repo)?;
            }
        }
    }
    Ok(())
}

/// Spawn `aigit-test -C <common_dir> _worker` detached in the background.
pub fn spawn_worker(repo: &Repo) -> Result<()> {
    spawn_background(repo, &repo.state_dir, "_worker")
}

/// Both the event worker and a baseline query use the same isolated checkout.
/// Wait before reading config or results, so a waiter sees the first run's
/// evidence. Only a fast worker can recover a crashed fast command.
pub(crate) fn fast_round<T>(
    repo: &Repo,
    run: impl FnOnce(&Repo, &StateDb, Config, &str) -> Result<T>,
) -> Result<T> {
    let mut fast = repo.clone();
    fast.state_dir.push("fast");
    std::fs::create_dir_all(&fast.state_dir)?;
    let lock = WorkerLock::acquire_blocking(&fast.state_dir)?;
    aigit_plugin_kit::git::clear_queries();
    let config = Config::load(&fast)?;
    let Some(main) = fast.main_commit()? else {
        return err("no_main", "主干不存在");
    };
    let fingerprint = config.fingerprint.clone();
    let db = StateDb::open(&fast.state_dir)?;
    cleanup_stale_running(&db, &fast)?;
    let result = run(&fast, &db, config, &main);
    db.clear_finished()?;
    drop(lock);
    // Also recover changes made without an event while the checkout was busy.
    if repo.main_commit()?.as_deref() != Some(&main)
        || aigit_diagnostics_kit::definition(&repo.common_dir)? != fingerprint
    {
        crate::fast::wake(repo, &Config::load(repo)?, true)?;
    }
    result
}

pub(crate) fn spawn_background(repo: &Repo, dir: &std::path::Path, entry: &str) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let common = repo.common_dir.to_string_lossy();
    let aigit_exe = aigit_plugin_kit::aigit::exe();
    let parent = crate::schedule::parent_job();
    let mut envs = vec![("AIGIT_EXE", aigit_exe.as_ref())];
    if let Some(parent) = &parent {
        envs.push((crate::schedule::PARENT_ENV, parent.as_os_str()));
    }
    platform::spawn_detached(
        &aigit_plugin_kit::platform::invoked_exe()?,
        &["-C", &common, entry],
        &repo.common_dir,
        &dir.join("worker.log"),
        &envs,
    )?;
    Ok(())
}

/// Until when background rounds pause. Landings that come in meanwhile are
/// tested together afterwards. A foreground `run` never waits for this.
pub(crate) fn resting_until(db: &StateDb, config: &Config) -> Result<Option<i64>> {
    if config.rest_hours == 0 {
        return Ok(None);
    }
    let ended = db
        .get_meta(round_commit::META_TESTED_AT)?
        .and_then(|at| at.parse::<i64>().ok());
    let until = ended.map(|at| at + i64::from(config.rest_hours) * 3600);
    Ok(until.filter(|until| *until > crate::now()))
}

/// Select a normal round for new work, or one automatic supplement for a
/// completed but inconclusive round on the same main and definition.
fn due_round(db: &StateDb, config: &Config, main: &str, retry: bool) -> Result<Option<RunOpts>> {
    if resting_until(db, config)?.is_some() {
        return Ok(None);
    }
    // Missing evidence for a required unit is normal work. For example, a
    // foreground --all run cannot settle named blocks under part mode.
    if evidence::round_due(db, config, main)? {
        return Ok(Some(RunOpts::default()));
    }
    if !retry {
        return Ok(None);
    }
    let used = db.get_meta(evidence::META_AUTO_RETRY)?.as_deref()
        == Some(&evidence::retry_identity(main, config));
    if used {
        return Ok(None);
    }
    let incomplete =
        !evidence::unverified(db)?.is_empty() || db.list_blocks()?.iter().any(|b| b.timed_out);
    Ok(incomplete.then(|| RunOpts {
        automatic_retry: true,
        ..RunOpts::default()
    }))
}

fn untested(repo: &Repo, retry: bool) -> Result<Option<(Config, String, StateDb, RunOpts)>> {
    aigit_plugin_kit::git::clear_queries();
    let config = Config::load(repo)?;
    // 等锁或测上一轮时运行机可能换了：先切换再测，否则刚发布的结论会被切换撤掉。
    crate::shared::follow(repo, &config)?;
    if !config.is_active() || config.receives() {
        return Ok(None);
    }
    let Some(main) = repo.main_commit()? else {
        return Ok(None);
    };
    let db = StateDb::open(&repo.state_dir)?;
    let Some(opts) = due_round(&db, &config, &main, retry)? else {
        return Ok(None);
    };
    Ok(Some((config, main, db, opts)))
}

/// Read-only post-drop check for whether main still needs testing or pending
/// notifications remain from a prior crash, without opening `state.db` writable
/// or quarantining outside `worker.lock`.
fn untested_commit_readonly(repo: &Repo, retry: bool) -> Result<Option<String>> {
    let config = Config::load(repo)?;
    let behind = crate::shared::behind(repo, &config)?;
    if !config.is_active() && !behind {
        return Ok(None);
    }
    let Some(main) = repo.main_commit()? else {
        return Ok(None);
    };
    if behind {
        return Ok(Some(main));
    }
    if config.receives() {
        let due = retry && crate::shared::delivery_due(repo, &config, &main)?;
        return Ok(due.then_some(main));
    }
    let due = match StateDb::open_if_exists(&repo.state_dir)? {
        Some(db) => {
            db.get_meta(crate::shared::PENDING_FACT)?.is_some()
                || db.get_meta(crate::shared::ACTIVE_ROUND)?.is_some()
                || db.get_running()?.is_some()
                || round_commit::has_pending_note(&db)?
                || due_round(&db, &config, &main, retry)?.is_some()
                || (retry
                    && (deliver::has_pending_tells(&db)?
                        || deliver::has_tells_work(&db, &config, &main, true)?))
        }
        None => true,
    };
    Ok(due.then_some(main))
}

/// If a previous worker crashed or was killed mid-command, terminate its
/// orphaned test-command process group before touching the shared test dir.
pub(crate) fn cleanup_stale_running(db: &StateDb, repo: &Repo) -> Result<()> {
    if let Some(prev) = db.get_running()? {
        if let Some(pgid) = prev.child_pgid {
            platform::terminate_stale_group(pgid, prev.started_at)?;
            crate::owned::recover(&repo.state_dir, prev.pid)?;
        }
        db.clear_running()?;
    }
    Ok(())
}

/// Background worker loop: holds `worker.lock`, tests latest `refs/aigit/main`
/// repeatedly until no new landings remain, then rechecks after dropping the lock.
pub fn run_worker(repo: &Repo) -> Result<()> {
    let mut retry = true;
    loop {
        let Some(lock) = WorkerLock::try_acquire(&repo.state_dir)? else {
            return Ok(());
        };
        aigit_plugin_kit::git::clear_queries();
        let config = Config::load(repo)?;
        crate::shared::follow(repo, &config)?;
        if config.receives() {
            return crate::shared::resume_delivery(repo, &config);
        }
        let tested = (|| -> Result<()> {
            if let Ok(db) = StateDb::open(&repo.state_dir) {
                cleanup_stale_running(&db, repo)?;
                crate::shared::finish_interrupted(repo, &db, &config)?;
                crate::shared::publish(repo, &db)?;
                round_commit::flush_pending_note(repo, &db)?;
                if let Ok(config) = Config::load(repo) {
                    deliver::flush_pending_tells(repo, &db, &config)?;
                }
            }
            while let Some((config, main, db, opts)) = untested(repo, retry)? {
                retry = false;
                engine::test_commit(repo, &db, &config, &main, opts)?;
            }
            if retry {
                retry = false;
                let config = Config::load(repo)?;
                if config.is_active() && !config.receives() {
                    let db = StateDb::open(&repo.state_dir)?;
                    deliver::flush_pending_tells(repo, &db, &config)?;
                    if let Some(main) = db.get_meta("last_tested")?.or(repo.main_commit()?) {
                        let unverified = evidence::unverified(&db)?;
                        deliver::reconcile_tells(repo, &db, &config, &main, &unverified)?;
                    }
                }
            }
            Ok(())
        })();
        if let Ok(db) = StateDb::open(&repo.state_dir) {
            db.clear_finished()?;
        }
        drop(lock);
        tested?;
        // Post-drop recheck: close the race where a landing arrived right before `drop(lock)`.
        if untested_commit_readonly(repo, false)?.is_none() {
            return Ok(());
        }
    }
}

fn skip_notice(config: &Config, force_all: bool) -> Option<&'static str> {
    if !config.is_configured() {
        Some("没有配测试命令")
    } else if !force_all && config.mode == Mode::Off {
        Some("aigit-test.mode 为 off，未运行测试（可用 --all 强制整套跑）")
    } else {
        None
    }
}

fn skipped_report(repo: &Repo, notice: &str) -> Result<RunReport> {
    Ok(RunReport {
        ok: true,
        skipped: true,
        shared: None,
        notice: Some(notice.to_string()),
        commit: repo.main_commit()?,
        passed: true,
        units: vec![],
        note: None,
    })
}

fn should_wake_worker(
    repo: &Repo,
    ran_config: &Config,
    main: &str,
    force_all: bool,
    run_ok: bool,
) -> bool {
    let Ok(Some(latest)) = untested_commit_readonly(repo, false) else {
        return false;
    };
    if latest != main {
        return true;
    }
    if !run_ok {
        return false;
    }
    let config_changed = Config::load(repo)
        .is_ok_and(|now| evidence::config_def_for(&now) != evidence::config_def_for(ran_config));
    if config_changed {
        return true;
    }
    force_all
        && repo
            .check_points(crate::NAME, &[crate::Point::OnEvent], "aigit test install")
            .is_ok_and(|r| r.complete)
}

/// Foreground `aigit test run [--all]`: waits for any active worker, tests latest main, returns.
pub fn run_foreground(repo: &Repo, opts: RunOpts) -> Result<RunReport> {
    run_requested(repo, opts, None)
}

pub(crate) fn run_requested(
    repo: &Repo,
    opts: RunOpts,
    mut remote: Option<(&str, &mut Vec<crate::records::Attempt>)>,
) -> Result<RunReport> {
    let force_all = opts.force_all;
    if let Some(notice) = skip_notice(&Config::load(repo)?, force_all) {
        return skipped_report(repo, notice);
    }
    let lock = if remote.is_some() {
        crate::remote::check_stop()?;
        crate::schedule::worker_lock(&repo.state_dir)?
    } else {
        WorkerLock::acquire_blocking(&repo.state_dir)?
    };
    // Reload config inside `worker.lock` so a run that waited behind another
    // worker never executes stale pre-lock config or prunes newly added blocks.
    let config = Config::load(repo)?;
    crate::shared::follow(repo, &config)?;
    if let Some(notice) = skip_notice(&config, force_all) {
        return skipped_report(repo, notice);
    }
    let Some(main) = repo.main_commit()? else {
        return err(
            "no_main",
            "主干 refs/aigit/main 不存在，请先运行 aigit init",
        );
    };
    if let Some((commit, attempts)) = remote.as_mut() {
        crate::remote::check_stop()?;
        if config.receives() || main != *commit {
            drop(lock);
            return crate::remote::isolated(repo, &config, commit, opts, attempts);
        }
    } else if config.receives() {
        return crate::shared::report(repo, &config, &main, opts);
    }
    let db = StateDb::open(&repo.state_dir)?;
    cleanup_stale_running(&db, repo)?;
    crate::shared::finish_interrupted(repo, &db, &config)?;
    let capture = remote
        .map(|(_, attempts)| crate::shared::sequence(&db).map(|before| (attempts, before)))
        .transpose()?;
    let res = engine::test_commit(repo, &db, &config, &main, opts);
    db.clear_finished()?;
    if let Some((attempts, before)) = capture {
        *attempts = crate::shared::attempts_after(&db, &main, before)?;
    }
    drop(db);
    drop(lock);
    // Wake the background worker if a newer landing arrived while we held the
    // lock, or if a successful run saw a concurrent config change / unsettled
    // `part` main under `--all`; never immediately re-spawn `_worker` for the
    // exact commit whose foreground run just errored.
    if should_wake_worker(repo, &config, &main, force_all, res.is_ok()) {
        let _ = spawn_worker(repo);
    }
    res
}
