//! 插件登记后，由底座 `aigit-resume` 隔一阵叫一次 `aigit-<名字> _resume`。
//! 各插件用自己的锁和持久状态决定有没有事要做、要不要把常驻程序起起来。
use crate::{Error, Result, git::Git, platform};
use std::path::Path;
use std::process::Command;

pub const PREFIX: &str = "aigit.resume.";

pub fn register(git: &Git, name: &str, enabled: bool) -> Result<bool> {
    let key = format!("{PREFIX}{name}");
    if !enabled {
        return git.unset_local_config(&key);
    }
    if git.config_local(&key)?.as_deref() == Some("v1") {
        return Ok(false);
    }
    git.set_local_config(&key, "v1")?;
    Ok(true)
}

/// 在旧程序还活着时保存启动路径。释放业务锁和子进程后从这个路径交接，
/// 避免 current 已换版时重新解析 argv[0] 又找回旧文件。
pub fn handoff(watch: &platform::ExeWatch) -> Result<()> {
    let path = watch.path();
    let mut command = Command::new(path);
    command.args(std::env::args_os().skip(1));
    platform::replace_process(&mut command)
        .map_err(|e| Error::new("handoff", format!("交接给 {} 失败：{e}", path.display())))
}

/// 只有派工插件登记了，才把一条后续消息交给卡片的原会话。是否有可续的卡由卡片判断。
pub fn follow_up(cwd: &Path, address: &str, key: &str, text: &str) -> Result<Option<String>> {
    let answer = crate::center::command_json(
        cwd,
        &[
            "card",
            "follow-up",
            "--agent",
            address,
            "--key",
            key,
            "--text",
            text,
            "--json",
        ],
    )?;
    Ok(answer["card"].as_str().map(str::to_owned))
}

pub fn dispatch_enabled(git: &Git) -> Result<bool> {
    Ok(git.config_local("aigit-card.ready.dispatch")?.as_deref() == Some("v1"))
}
