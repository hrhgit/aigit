//! Condition waiting, lock draining, and clock helpers for `aigit` integration tests.
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

/// Shared deadline across the test tree (prevents hangs under heavy load).
pub const WAIT_LIMIT: Duration = Duration::from_secs(120);

/// Poll until `done()` returns true, panicking after `WAIT_LIMIT`.
pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < WAIT_LIMIT,
            "timed out after {WAIT_LIMIT:?} waiting for: {what}"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Poll until `check()` returns `Ok(v)`; on timeout report both the condition and last state.
pub fn wait_until_ok<T, E: fmt::Display>(what: &str, mut check: impl FnMut() -> Result<T, E>) -> T {
    let start = Instant::now();
    loop {
        match check() {
            Ok(val) => return val,
            Err(state) => {
                assert!(
                    start.elapsed() < WAIT_LIMIT,
                    "timed out after {WAIT_LIMIT:?} waiting for {what}; last observed: {state}"
                );
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }
}

fn lock_free(data_dir: &Path, name: &str) -> bool {
    let lock = fs::File::open(data_dir.join(name));
    lock.map_or(true, |lock| lock.try_lock().is_ok())
}

/// Wait until every named lock file in `data_dir` is free twice running.
/// Returns the names of any locks still held if `limit` expires.
pub fn wait_locks_free(
    data_dir: &Path,
    locks: &[&str],
    limit: Duration,
) -> Result<(), Vec<String>> {
    let until = Instant::now() + limit;
    let mut quiet = 0;
    while quiet < 2 && Instant::now() < until {
        let all = locks.iter().all(|name| lock_free(data_dir, name));
        quiet = if all { quiet + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
    if quiet >= 2 {
        Ok(())
    } else {
        let held = locks
            .iter()
            .filter(|name| !lock_free(data_dir, name))
            .map(|name| (*name).to_string())
            .collect();
        Err(held)
    }
}

/// Wait until the wall-clock Unix second advances past now.
pub fn next_second() {
    let now_sec = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let start = now_sec();
    while now_sec() == start {
        std::thread::sleep(Duration::from_millis(20));
    }
}
