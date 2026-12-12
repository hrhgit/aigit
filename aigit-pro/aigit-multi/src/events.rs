//! `on-event`：只负责检查常驻同步程序是否在跑；没在跑且未停用时脱开拉起 `aigit-multi run`，立即退出 0。
//!
//! 常驻已运行时仅探测锁，不调 aigit、不碰远端、不起 git 进程（仓库由免子进程快路径发现）。

use crate::daemon_support::spawn_background_daemon;
use crate::{Repo, Result};
use aigit_plugin_kit::{fsutil, git::parse_bool};

/// 处理 `aigit-multi on-event`：`daemon.lock` 没被拿着且未停用时脱开拉起 `aigit-multi run`。
pub fn handle(repo: &Repo) -> Result<()> {
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    if fsutil::probe_lock_busy(&repo.daemon_lock_path())? {
        return Ok(());
    }
    if is_paused(repo) {
        return Ok(());
    }
    spawn_background_daemon(repo, true, false)?;
    Ok(())
}

fn is_paused(repo: &Repo) -> bool {
    match repo.config("aigit-multi.paused") {
        Ok(Some(v)) => parse_bool("aigit-multi.paused", Some(&v)) == Ok(true),
        _ => false,
    }
}
