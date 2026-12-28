//! 按本仓库的登记核对未完成的工作。各插件用自己的锁和持久状态决定要不要启动。
use crate::{Error, Result, aigit, git::Git, platform};
use std::process::{Command, Stdio};
use std::time::Duration;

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
pub fn tick(git: &Git) -> Result<()> {
    let mut failures = Vec::new();
    let mut check = |name: &str, mut command: Command| {
        command.env_remove("AIGIT_NO_RUNNER").stdin(Stdio::null());
        match platform::run_with_timeout(&mut command, None, Some(Duration::from_secs(30))) {
            Ok(out) if out.status.success() => (),
            Ok(out) => failures.push(format!("{name}：{} {}", out.status, String::from_utf8_lossy(&out.stderr))),
            Err(e) => failures.push(format!("{name}：{e}")),
        }
    };
    let mut cli = aigit::command(&git.common_dir);
    cli.args(["request", "--json", r#"{"protocol":2,"op":"main"}"#]);
    check("aigit", cli);
    let locator = aigit::PluginLocator::load(git);
    for (key, value) in git.config_local_regexp(r"^aigit\.resume\.")? {
        let name = &key[PREFIX.len()..];
        if value != "v1" || name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            failures.push(format!("不支持的登记 {key}={value}"));
            continue;
        }
        let Some(program) = locator.find(name) else {
            failures.push(format!("找不到 aigit-{name}"));
            continue;
        };
        let mut command = aigit::command_with(&git.common_dir, Some(program.as_os_str()));
        command.arg("_resume");
        check(name, command);
    }
    if failures.is_empty() {
        Ok(())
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
