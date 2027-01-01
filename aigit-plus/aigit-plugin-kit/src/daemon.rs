//! 插件登记后，由底座 `aigit-daemon` 隔一阵叫一次 `aigit-<名字> _tick`。
//! 各插件用自己的锁和持久状态决定有没有事要做、要不要把常驻程序起起来。
mod pending;
pub use pending::Pending;

use crate::{Error, Result, git::Git, platform};
use std::process::Command;

pub const PREFIX: &str = "aigit.daemon.";

pub fn register(git: &Git, name: &str, enabled: bool) -> Result<bool> {
    let key = format!("{PREFIX}{name}");
    if !enabled {
        return git.unset_local_config(&key);
    }
    if is_registered(git, name)? {
        return Ok(false);
    }
    git.set_local_config(&key, "v1")?;
    Ok(true)
}

pub fn is_registered(git: &Git, name: &str) -> Result<bool> {
    let value = git.config_local(&format!("{PREFIX}{name}"))?;
    Ok(value.as_deref() == Some("v1"))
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
