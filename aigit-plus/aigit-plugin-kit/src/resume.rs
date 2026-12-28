//! 按本仓库的登记核对未完成的工作。各插件用自己的锁和持久状态决定要不要启动。
use crate::{Error, Result, aigit, fsutil, git::Git, platform};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

pub mod service;

const PREFIX: &str = "aigit.resume.";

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

/// 用一次普通请求带起 CLI 自己的队列、跟进和事件投递。各插件独立核对，
/// 一家出错或超时不影响其他家。没有任何插件登记时也要核对 CLI。
pub fn tick(git: &Git) -> Result<bool> {
    // A timer and a sync daemon can visit the same repository. Keep the lock
    // in the short-lived checker so daemon handoff does not release it early.
    let Some(_lock) = fsutil::try_lock_exclusive(&git.data_dir.join("resume.lock"))? else {
        return Ok(false);
    };
    let mut failures = Vec::new();
    let check =
        |failures: &mut Vec<String>, name: &str, mut command: Command, input: Option<&[u8]>| {
            command.env_remove("AIGIT_NO_RUNNER");
            match platform::run_with_timeout(&mut command, input, Some(Duration::from_secs(30))) {
                Ok(platform::TimedOutput::Completed(out)) if out.status.success() => (),
                Ok(platform::TimedOutput::TimedOut { .. }) => {
                    failures.push(format!("{name}：核对超时"))
                }
                Ok(platform::TimedOutput::Completed(out)) => failures.push(format!(
                    "{name}：{} {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                )),
                Err(e) => failures.push(format!("{name}：{e}")),
            }
        };
    let mut cli = aigit::command(&git.common_dir);
    cli.arg("request");
    check(
        &mut failures,
        "aigit",
        cli,
        Some(br#"{"protocol":2,"op":"main"}"#),
    );
    let locator = aigit::PluginLocator::load(git);
    for (key, value) in git.config_local_regexp(r"^aigit\.resume\.")? {
        let name = &key[PREFIX.len()..];
        if value != "v1"
            || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            failures.push(format!("不支持的登记 {key}={value}"));
            continue;
        }
        let Some(program) = locator.find(name) else {
            failures.push(format!("找不到 aigit-{name}"));
            continue;
        };
        let mut command = aigit::command_with(&git.common_dir, Some(program.as_os_str()));
        command.arg("_resume");
        check(&mut failures, name, command, None);
    }
    if failures.is_empty() {
        Ok(true)
    } else {
        Err(Error::new("resume", failures.join("\n")))
    }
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
