//! Deciding when the queue runner (`aigit queue run`) has work and kicking it
//! in the background.
use super::checks::{Reasked, has_work_when_wanted, try_runner_lock};
use crate::center::{Center, MainInfo};
use crate::follow::{self, WalkNeed};
use aigit_core::platform;
use std::path::Path;

pub(super) fn launch(common: &Path, data_dir: &Path) -> std::io::Result<u32> {
    let exe = std::env::current_exe()?;
    let common_text = common.to_string_lossy();
    let args = ["-C", &common_text, "queue", "run", "--background"];
    platform::spawn_detached(&exe, &args, common, &data_dir.join("queue.log"))
}

/// Checks have their own selection and entry locks. They may be needed by
/// a follow callback that is itself waiting for a landing.
pub(super) fn spawn_runner(common: &Path, data_dir: &Path, checks: bool) -> bool {
    let _dispatch = if checks {
        match try_runner_lock(data_dir) {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => return false,
            Err(error) if error.code == "nested" => return false,
            Err(error) => {
                complain!("aigit: 没能检查队列处理程序的锁：{error}");
                return false;
            }
        }
    } else {
        None
    };
    if let Err(e) = launch(common, data_dir) {
        complain!("aigit: 没能启动队列处理程序：{e}");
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
        follow::walk_need(center, &info.main)
    };
    let record_due = super::record_gap::pending(center).unwrap_or_else(|error| {
        complain!("aigit: 无法查询核对进度：{}", error.message);
        None
    });
    if !queue_work && walk == WalkNeed::None && record_due.is_none() {
        return false;
    }
    let started = if queue_work {
        spawn_runner(&center.git.common, &center.dir, record_due.is_none())
    } else {
        super::wake::dispatch(center, &info.main, walk, record_due)
    };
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
