//! Sample the target before scanning. A ticket identifies an observation,
//! never an owner. Only the worktree lock grants permission to write.
use super::db::Target;
use super::progress::BusyLock;
use crate::center::Center;
use crate::mirror::{self, state::follows};
use crate::workdir;
use aigit_core::error::{Error, Result};
use aigit_core::git::MAIN;
use aigit_core::platform;
use std::path::Path;

pub(crate) fn connected(center: &Center, gitdir: &Path, head: &str) -> Result<()> {
    // Enlistment is durable before this read. Register the directory in
    // `follow_dir` immediately when already at `main` (without waking the
    // runner), or poke it when behind so it catches up without a full scan.
    let id = workdir::tracked_identity(gitdir)
        .ok_or_else(|| Error::new("workdir", "接入后未找到工作目录号"))?;
    let bytes = platform::path_bytes(gitdir.as_os_str())?;
    if center.git.ref_commit(MAIN)?.as_deref() == Some(head) {
        return center.cli.record_connected(&id.0, &bytes, head);
    }
    center.cli.poke_follow_dir(&id.0, &bytes)
}

/// A competing publisher can change either the target or its inventory
/// between the reads. Retry with a fresh Git observation, never the old one.
pub(super) fn observe(center: &Center) -> Result<Option<Target>> {
    loop {
        let before = center.cli.follow_target()?;
        center.git.rest();
        if !follows(center) || !center.main_branch_current()? {
            return Ok(None);
        }
        let Some(main) = center.git.ref_commit(MAIN)? else {
            return Ok(None);
        };
        if let Some(target) =
            center
                .cli
                .publish_target(before.as_ref(), &main, &center.main_branch)?
        {
            return Ok(Some(target));
        }
    }
}

/// Called both after wait registration and at command exit after worktree
/// locks were released. Never create files at paths read from a wait record.
pub(super) fn wake_ready(center: &Center) -> Result<bool> {
    let mut changed = false;
    for (id, bytes) in center.cli.waits()? {
        if BusyLock::decode(&bytes).is_none_or(|lock| lock.is_free()) {
            changed |= center.cli.wake(&id)?;
        }
    }
    Ok(changed)
}

pub(super) fn pending(center: &Center, main: &str, probe: bool) -> Result<bool> {
    if !follows(center) || main.is_empty() {
        return Ok(false);
    }
    let Some(t) = center.cli.follow_target()? else {
        return Ok(true);
    };
    if t.main != main || t.config != center.main_branch {
        return Ok(true);
    }
    // Even when a different directory is still running, an unlock is a new
    // wake. Register it before deciding whether this dispatch is a duplicate.
    Ok((probe && wake_ready(center)?) || center.cli.due(&t)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) enum WalkNeed {
    None,
    Spread,
    AlignOnly,
}

pub(crate) fn walk_need(center: &Center, main: &str) -> WalkNeed {
    match pending(center, main, true) {
        Ok(true) => WalkNeed::Spread,
        Err(e) => {
            complain!("aigit: 无法查询跟随进度：{}", e.message);
            WalkNeed::Spread
        }
        Ok(false) if mirror::needs_align(center, Some(main)).unwrap_or(false) => {
            WalkNeed::AlignOnly
        }
        Ok(false) => WalkNeed::None,
    }
}
