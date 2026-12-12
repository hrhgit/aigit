//! Event wakeup (`on-event`), detached background worker loop (`_worker`),
//! and foreground `run [--all]` entrypoint.

use crate::config::{Config, Mode};
use crate::deliver;
use crate::engine::{self, RunOpts, RunReport};
use crate::git::Repo;
use crate::round_commit;
use crate::state::{StateDb, WorkerLock, is_worker_locked};
use crate::{Result, err, platform};
use serde_json::Value;
use std::io::Read;

/// Handle `aigit-test on-event`: read JSONL events from stdin, ensure a detached
/// background worker is running on `landed` / `main_advanced` / `reverted`, and exit 0 promptly.
pub fn handle_on_event(repo: &Repo) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let moved = input.lines().any(|line| {
        let event = serde_json::from_str::<Value>(line.trim()).unwrap_or_default();
        matches!(
            event["kind"].as_str(),
            Some("landed" | "main_advanced" | "reverted")
        )
    });
    if !moved {
        return Ok(());
    }
    match Config::load(repo) {
        Err(e) => eprintln!("aigit-test: {}", e.message),
        Ok(config) if config.is_active() && !is_worker_locked(&repo.state_dir) => {
            spawn_worker(repo)?;
        }
        Ok(_) => {}
    }
    Ok(())
}

/// Spawn `aigit-test -C <common_dir> _worker` detached in the background.
pub fn spawn_worker(repo: &Repo) -> Result<()> {
    std::fs::create_dir_all(&repo.state_dir)?;
    let common = repo.common_dir.to_string_lossy();
    let aigit_exe = aigit_plugin_kit::aigit::exe();
    platform::spawn_detached(
        &std::env::current_exe()?,
        &["-C", &common, "_worker"],
        &repo.common_dir,
        &repo.state_dir.join("worker.log"),
        &[("AIGIT_EXE", &aigit_exe)],
    )?;
    Ok(())
}

/// What there is to test now: the configuration, main and the state, when
/// testing is on and main is not the commit tested last.
fn untested(repo: &Repo) -> Result<Option<(Config, String, StateDb)>> {
    let config = Config::load(repo)?;
    if !config.is_active() {
        return Ok(None);
    }
    let Some(main) = repo.main_commit()? else {
        return Ok(None);
    };
    let db = StateDb::open(&repo.state_dir)?;
    if db.get_meta("last_tested")?.as_deref() == Some(main.as_str()) {
        return Ok(None);
    }
    Ok(Some((config, main, db)))
}

/// Read-only post-drop check for whether main still needs testing or pending
/// notifications remain from a prior crash, without opening `state.db` writable
/// or quarantining outside `worker.lock`.
fn untested_commit_readonly(repo: &Repo) -> Result<Option<String>> {
    let config = Config::load(repo)?;
    if !config.is_active() {
        return Ok(None);
    }
    let Some(main) = repo.main_commit()? else {
        return Ok(None);
    };
    let (last_tested, has_pending) = match StateDb::open_if_exists(&repo.state_dir)? {
        Some(db) => (
            db.get_meta("last_tested")?,
            deliver::has_pending_tells(&db)? || round_commit::has_pending_note(&db)?,
        ),
        None => (None, false),
    };
    Ok((has_pending || last_tested.as_deref() != Some(main.as_str())).then_some(main))
}

/// If a previous worker crashed or was killed mid-command, terminate its
/// orphaned test-command process group before touching the shared test dir.
fn cleanup_stale_running(db: &StateDb) {
    if let Ok(Some(prev)) = db.get_running() {
        if prev.pid != std::process::id()
            && let Some(pgid) = prev.child_pgid
        {
            platform::terminate_stale_group(pgid, prev.started_at);
        }
        let _ = db.clear_running();
    }
}

/// Background worker loop: holds `worker.lock`, tests latest `refs/aigit/main`
/// repeatedly until no new landings remain, then rechecks after dropping the lock.
pub fn run_worker(repo: &Repo) -> Result<()> {
    loop {
        let Some(lock) = WorkerLock::try_acquire(&repo.state_dir)? else {
            return Ok(());
        };
        let tested = (|| -> Result<()> {
            if let Ok(db) = StateDb::open(&repo.state_dir) {
                cleanup_stale_running(&db);
                round_commit::flush_pending_note(repo, &db)?;
                if let Ok(config) = Config::load(repo) {
                    deliver::flush_pending_tells(repo, &db, &config)?;
                }
            }
            while let Some((config, main, db)) = untested(repo)? {
                engine::test_commit(repo, &db, &config, &main, RunOpts::default())?;
            }
            Ok(())
        })();
        if let Ok(db) = StateDb::open(&repo.state_dir) {
            let _ = db.clear_running();
        }
        drop(lock);
        tested?;
        // Post-drop recheck: close the race where a landing arrived right before `drop(lock)`.
        if untested_commit_readonly(repo)?.is_none() {
            return Ok(());
        }
    }
}

/// Foreground `aigit test run [--all]`: waits for any active worker, tests latest main, returns.
pub fn run_foreground(repo: &Repo, opts: RunOpts) -> Result<RunReport> {
    let force_all = opts.force_all;
    let config = Config::load(repo)?;
    let skipped = if !config.is_configured() {
        Some("没有配测试命令")
    } else if !force_all && config.mode == Mode::Off {
        Some("aigit-test.mode 为 off，未运行测试（可用 --all 强制整套跑）")
    } else {
        None
    };
    if let Some(notice) = skipped {
        return Ok(RunReport {
            ok: true,
            skipped: true,
            notice: Some(notice.to_string()),
            commit: repo.main_commit()?,
            passed: true,
            units: vec![],
            note: None,
        });
    }
    let lock = WorkerLock::acquire_blocking(&repo.state_dir)?;
    let Some(main) = repo.main_commit()? else {
        return err(
            "no_main",
            "主干 refs/aigit/main 不存在，请先运行 aigit init",
        );
    };
    let db = StateDb::open(&repo.state_dir)?;
    cleanup_stale_running(&db);
    let res = engine::test_commit(repo, &db, &config, &main, opts);
    let _ = db.clear_running();
    drop(db);
    drop(lock);
    // Wake the background worker only if a newer landing reached main while
    // we held the lock; never immediately re-spawn `_worker` for the exact
    // commit whose foreground run just errored.
    if matches!(untested_commit_readonly(repo), Ok(Some(latest)) if latest != main) {
        let _ = spawn_worker(repo);
    }
    res
}
