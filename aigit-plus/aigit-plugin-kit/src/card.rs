//! 把消息交给任务卡，由派出去的会话接着做。
use crate::{Result, git::Git};
use std::path::Path;

/// 地址是宿主名时开新卡，宿主/会话号时由卡片判断是否有可续的卡。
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

/// 纯对话先交给当前正在做事的派工会话。有消息号时也可接续已完成的卡。
pub fn steer(
    cwd: &Path,
    address: &str,
    key: Option<&str>,
    text: &str,
) -> Result<Option<serde_json::Value>> {
    let mut args = vec!["card", "follow-up", "--agent", address];
    if let Some(key) = key {
        args.extend(["--key", key]);
    }
    args.extend(["--text", text, "--steer", "--json"]);
    let answer = crate::center::command_json(cwd, &args)?;
    Ok(answer["card"].is_string().then_some(answer))
}

pub fn dispatch_enabled(git: &Git) -> Result<bool> {
    Ok(git.config_local("aigit-card.ready.dispatch")?.as_deref() == Some("v1"))
}

/// 后台采集模型与实际派工使用同一份程序搜索路径。
pub fn search_path(git: &Git) -> Result<std::ffi::OsString> {
    use std::env;
    let mut dirs = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    if let Some(saved) = git.config_local("aigit-dispatch.path")? {
        for dir in env::split_paths(&saved) {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    env::join_paths(dirs).map_err(|e| crate::Error::new("path", e.to_string()))
}
