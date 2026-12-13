//! Deciding when the queue runner (`aigit queue run`) has work and kicking it
//! in the background without a separate `.kick` marker file.
use super::checks::{RUNNER_LOCK, Reasked, has_work_when_wanted};
use crate::center::{Center, MainInfo};
use crate::follow::{self, WalkNeed};
use aigit_core::platform::{self, lock_at, try_take};
use std::path::Path;

/// Start `aigit queue run` in the background unless `AIGIT_NO_RUNNER` is set or
/// a runner already holds `lock`, the lock of the phase that has work.
/// Returns true only if this call started a runner. An existing walker may
/// already be waiting in external code, past its last event handoff.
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
        Ok(false) => return false,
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

/// When entries are waiting (`info.wanted > 0`), read `op: "queue"` so the
/// kernel runs a `queue::pass` and report whether any check needs asking.
pub(crate) fn probe_work(center: &Center, info: &MainInfo) -> bool {
    if info.wanted <= 0 {
        return false;
    }
    let empty = Reasked::new();
    has_work_when_wanted(center, &empty).unwrap_or(false)
}

/// Using a fresh `info` (read AFTER any `probe_work` and `close_gone`),
/// start `aigit queue run` in the background if queue checks need asking,
/// idle work directories need `spread`, or `aigit.main` needs aligning.
///
/// Checks wake the runner only when `runner.lock` is free and the walk only
/// when `spread.lock` is free: a runner sitting in a slow `followCommand`
/// does not keep a new check from being asked, and a walk already under way
/// looks again after letting go instead of a second process waiting for it.
///
/// Returns `true` when the queue is empty (`info.wanted == 0`) and a
/// newly started runner is only catching up idle work directories
/// (`spread`), so `CenterSession::finish` can defer `plugin::kick` to that
/// runner's exit instead of racing `on-event` plugins against `spread` (a
/// walk that may call a `followCommand` hands events over before it).
pub(crate) fn kick_with(center: &Center, info: &MainInfo, queue_work: bool) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let walk = if queue_work {
        WalkNeed::None
    } else {
        follow::walk_need(center, Some(&info.main))
    };
    let lock = match (queue_work, walk) {
        (true, _) => RUNNER_LOCK,
        (false, WalkNeed::Spread | WalkNeed::AlignOnly) => follow::LOCK,
        (false, WalkNeed::None) => return false,
    };
    let started = spawn_runner(&center.git.common, &center.dir, lock);
    started && info.wanted == 0 && walk == WalkNeed::Spread
}

/// Probe queue work (if any), re-read fresh main if a queue pass ran, and
/// start `aigit queue run` in the background when work remains.
pub(crate) fn kick(center: &Center) -> bool {
    if std::env::var_os("AIGIT_NO_RUNNER").is_some() {
        return false;
    }
    let Ok(first) = center.main_info(true) else {
        return false;
    };
    let queue_work = probe_work(center, &first);
    let fresh = if first.wanted > 0 {
        center.main_info(true).unwrap_or(first)
    } else {
        first
    };
    kick_with(center, &fresh, queue_work)
}
