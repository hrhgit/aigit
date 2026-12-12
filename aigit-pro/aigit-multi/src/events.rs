//! `on-event`：只负责检查常驻同步程序是否在跑；没在跑就脱开拉起 `aigit-multi run`，立即退出 0。
//!
//! 不调 aigit、不碰远端、不起 git 进程（仓库由免子进程快路径发现）。

use crate::{Repo, Result};
use aigit_plugin_kit::{fsutil, platform};
use std::ffi::OsStr;

/// 处理 `aigit-multi on-event`：`daemon.lock` 没被拿着时脱开拉起 `aigit-multi run`。
pub fn handle(repo: &Repo) -> Result<()> {
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    if fsutil::probe_lock_busy(&repo.daemon_lock_path())? {
        return Ok(());
    }
    let exe = platform::invoked_exe()?;
    platform::spawn_detached(
        &exe,
        &["run"],
        &repo.common_dir,
        &repo.daemon_log_path(),
        &[("AIGIT_MULTI_FROM_EVENT", OsStr::new("1"))],
    )?;
    Ok(())
}
