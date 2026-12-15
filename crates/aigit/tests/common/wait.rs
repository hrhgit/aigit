//! Condition waiting, lock draining, child timeouts, and clock helpers for `aigit` integration tests.
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Output};
use std::time::{Duration, Instant};

/// Shared deadline across the test tree (prevents hangs under heavy load).
pub const WAIT_LIMIT: Duration = Duration::from_secs(120);

/// Release a paused child before joining the scoped thread, even on panic.
pub struct ReleaseGate<'a>(pub &'a Path);

impl Drop for ReleaseGate<'_> {
    fn drop(&mut self) {
        let _ = fs::write(self.0.join("go"), "");
    }
}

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
    lock.map_or(true, |lock| match lock.try_lock() {
        Ok(()) => {
            let _ = lock.unlock();
            true
        }
        Err(_) => false,
    })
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

/// Dynamic per-entry runner locks under `<data_dir>/runner-locks/*.lock`.
/// Returns empty immediately when `runner-locks/` does not exist.
fn dynamic_runner_locks(data_dir: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Ok(entries) = fs::read_dir(data_dir.join("runner-locks")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            text.ends_with(".lock")
                .then(|| (format!("runner-locks/{text}"), entry.path()))
        })
        .collect()
}

/// A worker can outlive the queue and branch phases. Probe the actual
/// worktree writers when a test explicitly asks the whole lab to settle.
fn work_locks(data_dir: &Path) -> Vec<(String, std::path::PathBuf)> {
    let Some(git) = data_dir.parent() else {
        return Vec::new();
    };
    let mut locks = vec![("main/aigit-work.lock".into(), git.join("aigit-work.lock"))];
    if let Ok(entries) = fs::read_dir(git.join("worktrees")) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            locks.push((
                format!("worktrees/{}/aigit-work.lock", name.to_string_lossy()),
                entry.path().join("aigit-work.lock"),
            ));
        }
    }
    locks
}

/// Wait until every named lock file in `data_dir` (plus any dynamic
/// `event-locks/*.event.lock` files when present) is free twice running.
/// Returns the names of any locks still held if `limit` expires.
pub fn wait_locks_free(
    data_dir: &Path,
    locks: &[&str],
    limit: Duration,
) -> Result<(), Vec<String>> {
    drain_locks(data_dir, locks, limit, false)
}

pub(super) fn drain_locks(
    data_dir: &Path,
    locks: &[&str],
    limit: Duration,
    include_worktrees: bool,
) -> Result<(), Vec<String>> {
    let until = Instant::now() + limit;
    let mut quiet = 0;
    let mut held = Vec::new();
    while quiet < 2 && Instant::now() < until {
        let writers = if include_worktrees {
            work_locks(data_dir)
        } else {
            Vec::new()
        };
        held = locks
            .iter()
            .map(|name| (name.to_string(), data_dir.join(name)))
            .chain(dynamic_event_locks(data_dir))
            .chain(dynamic_runner_locks(data_dir))
            .chain(writers)
            .filter_map(|(name, path)| (!path_lock_free(&path)).then_some(name))
            .collect();
        quiet = if held.is_empty() { quiet + 1 } else { 0 };
        std::thread::sleep(Duration::from_millis(5));
    }
    if quiet >= 2 { Ok(()) } else { Err(held) }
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
