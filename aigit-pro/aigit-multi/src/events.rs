//! `on-event`：只负责检查常驻同步程序是否在跑；没在跑且未停用时脱开拉起 `aigit-multi run`，立即退出 0。
//!
//! 常驻已运行时仅探测锁，不调 aigit、不碰远端、不起 git 进程（仓库由免子进程快路径发现）。

use crate::daemon_support::{BackgroundMode, spawn_background_daemon};
use crate::{Repo, Result};

/// 处理 `aigit-multi on-event`：`daemon.lock` 没被拿着且未停用时脱开拉起 `aigit-multi run`。
pub fn handle(repo: &Repo) -> Result<()> {
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    if repo.is_daemon_running()? {
        return Ok(());
    }
    // 使用 git 的 --type=bool 口径（无值配置项也视为 true），与 Config::load 保持一致。
    if repo
        .config_bool("aigit-multi.paused", false)
        .unwrap_or(false)
    {
        return Ok(());
    }
    spawn_background_daemon(repo, BackgroundMode::Event)?;
    Ok(())
}
