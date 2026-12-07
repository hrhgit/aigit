//! Event wakeup (`on-event`), detached background worker loop (`_worker`),
//! and foreground `run [--all]` entrypoint.

use crate::config::{Config, Mode};
use crate::engine::{self, RunReport};
use crate::git::Repo;
use crate::notify;
use crate::state::{StateDb, WorkerLock, is_worker_locked};
use crate::{Result, err, platform};
use serde_json::Value;
use std::ffi::OsStr;
use std::io::Read;

/// Handle `aigit-test on-event`: read JSONL events from stdin, ensure a detached
/// background worker is running on `landed` / `main_advanced` / `reverted`, and exit 0 promptly.
pub fn handle_on_event(repo: &Repo) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;

    let mut saw_opened = false;
    let mut saw_main_move = false;
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        match val.get("kind").and_then(Value::as_str) {
            Some("opened") => saw_opened = true,
            Some("landed" | "main_advanced" | "reverted") => saw_main_move = true,
            _ => {}
        }
    }

    if saw_opened
        && !saw_main_move
        && let Ok(db) = StateDb::open(&repo.state_dir)
    {
        notify::snapshot_change_dirs(repo, &db);
    }

    if !saw_main_move {
        return Ok(());
    }

    let config = match Config::load(repo) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("aigit-test: {e}");
            return Ok(());
        }
    };
    if config.mode == Mode::Off || !config.is_configured() {
        return Ok(());
    }
    if is_worker_locked(&repo.state_dir) {
        return Ok(());
    }
    spawn_worker(repo)?;
    Ok(())
}

/// Spawn `aigit-test -C <common_dir> _worker` detached in the background.
pub fn spawn_worker(repo: &Repo) -> Result<()> {
    repo.ensure_state_dir()?;
    let exe = std::env::current_exe()?;
    let common_str = repo.common_dir.to_string_lossy().into_owned();
    let log = repo.state_dir.join("worker.log");
    let aigit_exe = notify::aigit_exe();
    let envs: Vec<(&str, &OsStr)> = vec![
        ("AIGIT_EXE", aigit_exe.as_os_str()),
        ("AIGIT_DIR", repo.aigit_dir.as_os_str()),
    ];
    platform::spawn_detached(
        &exe,
        &["-C", &common_str, "_worker"],
        &repo.common_dir,
        &log,
        &envs,
    )?;
    Ok(())
}

/// Background worker loop: holds `worker.lock`, tests latest `refs/aigit/main`
/// repeatedly until no new landings remain, then rechecks after dropping the lock.
pub fn run_worker(repo: &Repo) -> Result<()> {
    loop {
        let Some(lock) = WorkerLock::try_acquire(&repo.state_dir)? else {
            return Ok(());
        };
        let loop_res = worker_locked_loop(repo);
        if let Ok(db) = StateDb::open(&repo.state_dir) {
            let _ = db.clear_running();
        }
        drop(lock);
        loop_res?;

        // Post-drop recheck: close the race where a landing arrived right before `drop(lock)`.
        let config = Config::load(repo)?;
        if config.mode == Mode::Off || !config.is_configured() {
            return Ok(());
        }
        let Some(main) = repo.main_commit()? else {
            return Ok(());
        };
        let db = StateDb::open(&repo.state_dir)?;
        if db.get_meta("last_tested")?.as_deref() == Some(main.as_str()) {
            return Ok(());
        }
    }
}

fn worker_locked_loop(repo: &Repo) -> Result<()> {
    loop {
        let config = Config::load(repo)?;
        if config.mode == Mode::Off || !config.is_configured() {
            return Ok(());
        }
        let Some(main) = repo.main_commit()? else {
            return Ok(());
        };
        let db = StateDb::open(&repo.state_dir)?;
        if db.get_meta("last_tested")?.as_deref() == Some(main.as_str()) {
            return Ok(());
        }
        notify::snapshot_change_dirs(repo, &db);
        let _ = engine::test_commit(repo, &db, &config, &main, false)?;
    }
}

/// Foreground `aigit test run [--all]`: waits for any active worker, tests latest main, returns.
pub fn run_foreground(repo: &Repo, force_all: bool) -> Result<RunReport> {
    let config = Config::load(repo)?;
    if !config.is_configured() {
        return Ok(RunReport {
            ok: true,
            skipped: true,
            notice: Some("没有配测试命令".to_string()),
            commit: repo.main_commit()?,
            passed: true,
            units: vec![],
            note: None,
        });
    }
    if !force_all && config.mode == Mode::Off {
        return Ok(RunReport {
            ok: true,
            skipped: true,
            notice: Some("aigit-test.mode 为 off，未运行测试（可用 --all 强制整套跑）".to_string()),
            commit: repo.main_commit()?,
            passed: true,
            units: vec![],
            note: None,
        });
    }
    let _lock = WorkerLock::acquire_blocking(&repo.state_dir)?;
    let Some(main) = repo.main_commit()? else {
        return err(
            "no_main",
            "主干 refs/aigit/main 不存在，请先运行 aigit init",
        );
    };
    let db = StateDb::open(&repo.state_dir)?;
    notify::snapshot_change_dirs(repo, &db);
    let res = engine::test_commit(repo, &db, &config, &main, force_all);
    let _ = db.clear_running();
    res
}
