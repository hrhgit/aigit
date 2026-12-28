//! 核对一个仓库：叫每个登记过的插件看看有没有要接着做的。
use aigit_plugin_kit::{Error, Result, aigit, fsutil, git::Git, platform, resume};
use std::process::Command;
use std::time::Duration;

/// 用一次普通请求带起 CLI 自己的队列、跟进和事件投递。各插件独立核对，
/// 一家出错或超时不影响其他家。没有任何插件登记时也要核对 CLI。
pub fn tick(git: &Git) -> Result<bool> {
    // 常驻的在核对时，手动的那次不用再来一遍。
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
        let name = &key[resume::PREFIX.len()..];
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
