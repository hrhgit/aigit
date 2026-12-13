//! Deciding when the queue runner (`aigit queue run`) has work and kicking it
//! in the background without a separate `.kick` marker file.
use super::ask;
use super::spread::needs_spread_at;
use crate::center::{Center, MainInfo};
use crate::mirror;
use aigit_core::error::Result;
use aigit_core::platform::{self, LockGuard, lock_at, now, try_take};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

/// Lock of the check-dispatch phase of `queue run` inside `<data-dir>`.
pub const RUNNER_LOCK: &str = "runner.lock";

/// Lock of the walk phase of `queue run` (aligning the branch `main`,
/// spreading main to the directories) inside `<data-dir>`.
pub const SPREAD_LOCK: &str = "spread.lock";

/// Default `aigit.reaskAfter` seconds (10 minutes; 0 disables re-asking).
const DEFAULT_REASK_SECS: u64 = 600;

/// Try to take the exclusive runner lock (`runner.lock`) without blocking.
pub fn try_runner_lock(data_dir: &Path) -> Result<Option<LockGuard>> {
    LockGuard::try_take(&data_dir.join(RUNNER_LOCK))
}

/// Start `aigit queue run` in the background unless `AIGIT_NO_RUNNER` is set or
/// a runner already holds `lock`, the lock of the phase that has work.
/// Returns whether a runner now works on that phase.
///
/// Wakeups are never lost without a separate `.kick` file: every caller finishes
/// its state mutation (queue write, main ref move, `spread_seen` delete, or
/// releasing `aigit-work.lock`) BEFORE testing the lock, and the holder
/// re-checks real state AFTER dropping it.
fn spawn_runner(common: &Path, data_dir: &Path, lock: &str) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let ready = || try_take(&lock_at(&data_dir.join(lock))?);
    match ready() {
        Ok(true) => {}
        Ok(false) => return true,
        Err(error) => {
            eprintln!("aigit: 没能检查队列处理程序的锁：{error}");
            return false;
        }
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let common_text = common.to_string_lossy().into_owned();
    let log = data_dir.join("queue.log");
    if let Err(e) =
        platform::spawn_detached(&exe, &["-C", &common_text, "queue", "run"], common, &log)
    {
        eprintln!("aigit: 没能启动队列处理程序：{e}");
        return false;
    }
    true
}

/// Next check to invoke for an active queue entry (`pre-land` check `by`).
pub(super) struct AskWork {
    pub entry: Value,
    pub by: String,
    pub is_reask: bool,
}

fn find_next_work(
    entries: &[Value],
    reask_after: i64,
    ts: i64,
    reasked: &HashSet<(i64, String, String)>,
) -> Option<AskWork> {
    for entry in entries {
        let Some(cand) = entry["candidate"].as_str().filter(|c| !c.is_empty()) else {
            continue;
        };
        let entry_id = entry["entry"].as_i64().unwrap_or(0);
        let checks = entry["checks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        for c in checks {
            let Some(by) = c["by"].as_str() else {
                continue;
            };
            match c["decision"].as_str() {
                Some("pass") => continue,
                None => {
                    return Some(AskWork {
                        entry: entry.clone(),
                        by: by.to_string(),
                        is_reask: false,
                    });
                }
                Some("pending") => {
                    let key = (entry_id, cand.to_string(), by.to_string());
                    let due = reask_after > 0
                        && !reasked.contains(&key)
                        && c["time"].as_i64().is_some_and(|t| ts - t >= reask_after);
                    if due {
                        return Some(AskWork {
                            entry: entry.clone(),
                            by: by.to_string(),
                            is_reask: true,
                        });
                    }
                    // Stop asking later checks on this entry while this one is pending.
                    break;
                }
                _ => break,
            }
        }
    }
    None
}

pub(super) fn next_ask_work(
    center: &Center,
    q: &Value,
    reasked: &HashSet<(i64, String, String)>,
) -> Option<AskWork> {
    let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if entries.is_empty() {
        return None;
    }
    let reask_after = center
        .git
        .config_secs("aigit.reaskAfter", DEFAULT_REASK_SECS)
        .as_secs() as i64;
    find_next_work(entries, reask_after, now(), reasked)
}

/// Whether the queue currently has askable or due-reask work (used by
/// `kick_runner` and `mirror::align`).
pub fn has_queue_work(center: &Center) -> Result<bool> {
    let empty = HashSet::new();
    has_queue_work_with(center, &empty)
}

pub(super) fn has_queue_work_with(
    center: &Center,
    reasked: &HashSet<(i64, String, String)>,
) -> Result<bool> {
    let info = center.main_info(true)?;
    if info.wanted == 0 {
        return Ok(false);
    }
    has_queue_work_when_wanted(center, reasked)
}

fn has_queue_work_when_wanted(
    center: &Center,
    reasked: &HashSet<(i64, String, String)>,
) -> Result<bool> {
    let q = ask(center, json!({"op": "queue", "all": false}))?;
    Ok(next_ask_work(center, &q, reasked).is_some())
}

/// When entries are waiting (`info.wanted > 0`), read `op: "queue"` so the
/// kernel runs a `queue::pass` and report whether any check needs asking.
pub fn probe_queue_work(center: &Center, info: &MainInfo) -> bool {
    if info.wanted <= 0 {
        return false;
    }
    let empty = HashSet::new();
    has_queue_work_when_wanted(center, &empty).unwrap_or(false)
}

/// Using a fresh `info` (read AFTER any `probe_queue_work` and `close_gone`),
/// start `aigit queue run` in the background if queue checks need asking,
/// idle work directories need `spread`, or `aigit.main` needs aligning.
///
/// Checks wake the runner only when `runner.lock` is free and the walk only
/// when `spread.lock` is free: a runner sitting in a slow `followCommand`
/// does not keep a new check from being asked, and a walk already under way
/// looks again after letting go instead of a second process waiting for it.
///
/// Returns `true` when the queue is empty (`info.wanted == 0`) and an
/// active/freshly-started runner is only catching up idle work directories
/// (`spread`), so `CenterSession::finish` can defer `plugin::kick` to that
/// runner's exit instead of racing `on-event` plugins against `spread` (a
/// walk that may call a `followCommand` hands events over before it).
pub fn kick_runner_with(center: &Center, info: &MainInfo, queue_work: bool) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let need_spread = !queue_work && needs_spread_at(center, Some(&info.main)).unwrap_or(false);
    let need_align = !queue_work
        && !need_spread
        && mirror::needs_align(center, Some(&info.main)).unwrap_or(false);
    let lock = match (queue_work, need_spread || need_align) {
        (true, _) => RUNNER_LOCK,
        (false, true) => SPREAD_LOCK,
        (false, false) => return false,
    };
    let active = spawn_runner(&center.git.common, &center.dir, lock);
    active && info.wanted == 0 && need_spread
}

/// Probe queue work (if any), re-read fresh main if a queue pass ran, and
/// start `aigit queue run` in the background when work remains.
pub fn kick_runner(center: &Center, known_main: Option<&MainInfo>) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let first = match known_main {
        Some(info) => info.clone(),
        None => match center.main_info(true) {
            Ok(info) => info,
            Err(_) => return false,
        },
    };
    let queue_work = probe_queue_work(center, &first);
    let fresh = if first.wanted > 0 {
        center.main_info(true).unwrap_or(first)
    } else {
        first
    };
    kick_runner_with(center, &fresh, queue_work)
}
