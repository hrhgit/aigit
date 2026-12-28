//! 把消息交给任务卡，由派出去的会话接着做。
use crate::{Result, git::Git};
use std::path::Path;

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
