//! Condition waiting, lock draining, child timeouts, and clock helpers for `aigit` integration tests.
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Output};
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

fn path_lock_free(path: &Path) -> bool {
    let lock = fs::File::options()
        .write(true)
        .open(path)
        .or_else(|_| fs::File::open(path));
    lock.map_or(true, |lock| lock.try_lock().is_ok())
}

fn lock_free(data_dir: &Path, name: &str) -> bool {
    path_lock_free(&data_dir.join(name))
}

/// Dynamic per-subscriber locks under `<data_dir>/event-locks/*.event.lock`.
/// Returns empty immediately when `event-locks/` does not exist (no scan overhead).
fn dynamic_event_locks(data_dir: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = fs::read_dir(data_dir.join("event-locks")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            text.ends_with(".event.lock")
                .then(|| (format!("event-locks/{text}"), entry.path()))
        })
        .collect()
}

/// Wait until every named lock file in `data_dir` (plus any dynamic
/// `event-locks/*.event.lock` files when present) is free twice running.
/// Returns the names of any locks still held if `limit` expires.
pub fn wait_locks_free(
    data_dir: &Path,
    locks: &[&str],
    limit: Duration,
) -> Result<(), Vec<String>> {
    let until = Instant::now() + limit;
    let mut quiet = 0;
    while quiet < 2 && Instant::now() < until {
        let all = locks.iter().all(|name| lock_free(data_dir, name))
            && dynamic_event_locks(data_dir)
                .iter()
                .all(|(_, path)| path_lock_free(path));
        quiet = if all { quiet + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
    if quiet >= 2 {
        Ok(())
    } else {
        let mut held: Vec<String> = locks
            .iter()
            .filter(|name| !lock_free(data_dir, name))
            .map(|name| (*name).to_string())
            .collect();
        held.extend(
            dynamic_event_locks(data_dir)
                .into_iter()
                .filter(|(_, path)| !path_lock_free(path))
                .map(|(name, _)| name),
        );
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

/// Wait for `child` to exit within `limit` while draining piped stdout/stderr;
/// kill it and panic with `what` and captured output if the deadline expires.
pub fn wait_child_output(what: &str, mut child: Child, limit: Duration) -> Output {
    let stdout = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Ok(None) => {
                let pid = child.id();
                let _ = child.kill();
                let _ = child.wait();
                let out = stdout
                    .and_then(|h| h.join().ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let err = stderr
                    .and_then(|h| h.join().ok())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                panic!(
                    "timed out after {limit:?} waiting for child (pid={pid}), killed: {what}\nstdout:\n{out}\nstderr:\n{err}"
                );
            }
            Err(e) => panic!("failed waiting for child ({what}): {e}"),
        }
    };
    let out = stdout.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = stderr.and_then(|h| h.join().ok()).unwrap_or_default();
    Output {
        status,
        stdout: out,
        stderr: err,
    }
}
