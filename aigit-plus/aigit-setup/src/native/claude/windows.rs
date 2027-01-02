//! Tells whether Claude Code for Windows reaches this repository through the
//! WSL share. WSL may see neither the Windows drives nor its programs, and
//! Windows cannot check a repository on the share, so the answer is whether
//! an event has actually arrived.

use super::ID;
use crate::native::setup::Notice;
use aigit_plugin_kit::{git, platform};
use std::path::Path;
use std::time::{Duration, SystemTime};

pub(super) fn notice(cwd: &Path) -> Option<Notice> {
    let data = git::discover_dirs(cwd, false).ok()?.data_dir();
    if let Some(at) = std::fs::metadata(data.join("agent").join(format!("windows-{ID}")))
        .ok()
        .and_then(|m| m.modified().ok())
    {
        let age = SystemTime::now().duration_since(at).unwrap_or_default();
        return Some(Notice::new(
            "windows_claude_connected",
            format!(
                "Windows 版 Claude 已接上，最近一次从 WSL 共享目录转来 hook 是{}",
                ago(age)
            ),
        ));
    }
    platform::is_wsl().then(|| {
        Notice::new(
            "windows_claude_not_seen",
            "还没收到过 Windows 版 Claude 转来的 hook，用它打开本仓库可能没有记录。要接上，请在 Windows 的一个本地 git 仓库里运行 aigit setup --host claude，再重开会话",
        )
    })
}

fn ago(age: Duration) -> String {
    match age.as_secs() / 60 {
        0 => "刚才".into(),
        minutes @ 1..60 => format!(" {minutes} 分钟前"),
        minutes @ 60..1440 => format!(" {} 小时前", minutes / 60),
        minutes => format!(" {} 天前", minutes / 1440),
    }
}
