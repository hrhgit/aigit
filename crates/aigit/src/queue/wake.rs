//! One replaceable request per center. Only the handoff holds the lock. A new
//! main, connection or released directory can run past a slow older callback.
//! The worker still discovers all work from Git and the normal follow tables.
use super::kick;
use crate::background;
use crate::center::Center;
use crate::follow::WalkNeed;
use aigit_core::error::Result;
use std::sync::atomic::{AtomicUsize, Ordering};

fn handoff(center: &Center, main: &str, walk: WalkNeed, record_due: Option<i64>) -> Result<bool> {
    let key = serde_json::to_string(&(
        main,
        &center.main_branch,
        center.cli.follow_wake()?,
        walk,
        record_due,
    ))?;
    background::wake::handoff(&center.dir.join("cli/wake-v1"), key, || {
        kick::launch(&center.git.common, &center.dir)
    })
}

pub(super) fn dispatch(
    center: &Center,
    main: &str,
    walk: WalkNeed,
    record_due: Option<i64>,
) -> bool {
    if !aigit_core::git::local_config_unchanged() {
        return kick::spawn_runner(&center.git.common, &center.dir, false);
    }
    handoff(center, main, walk, record_due).unwrap_or_else(|error| {
        complain!("aigit: 无法交接跟进任务：{error}");
        kick::spawn_runner(&center.git.common, &center.dir, false)
    })
}

pub(crate) fn retire(center: &Center) {
    if background::on() {
        background::wake::retire(&center.dir.join("cli/wake-v1"));
    }
}

// A background CLI process serves one center. Alignment runs before the
// parallel walk. If it blocks, or every worker is in an external program,
// a later wake must be able to start independent work even at the same main.
static WAITING: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct FollowWait;

impl FollowWait {
    pub(crate) fn enter(center: &Center, main_checkout: bool) -> Option<Self> {
        if !background::on() {
            return None;
        }
        let waiting = WAITING.fetch_add(1, Ordering::Relaxed) + 1;
        if main_checkout || waiting == crate::follow::WORKERS {
            retire(center);
        }
        Some(Self)
    }
}

impl Drop for FollowWait {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::Relaxed);
    }
}
