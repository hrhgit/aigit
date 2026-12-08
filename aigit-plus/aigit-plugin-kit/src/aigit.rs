//! 跑 aigit：只经它的命令和 JSON 来往。

use serde_json::Value;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// 叫起我们的那个 aigit（`AIGIT_EXE`）；没有就用 PATH 上的。
pub fn exe() -> OsString {
    match std::env::var_os("AIGIT_EXE") {
        Some(v) if !v.is_empty() => v,
        _ => OsString::from("aigit"),
    }
}

/// 在 `cwd` 里跑一条 aigit，`input` 写进它的标准输入。不带 `GIT_DIR`：aigit
/// 自己从目录找仓库。没能运行是 `None`。
pub fn run(cwd: &Path, args: &[&str], input: Option<&[u8]>) -> Option<Output> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = Command::new(exe())
        .args(args)
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        let _ = stdin.write_all(input);
    }
    child.wait_with_output().ok()
}

/// 跑一条 aigit：退出码是不是 0，标准输出读成的 JSON（读不出是 `null`）。
pub fn json(cwd: &Path, args: &[&str]) -> Option<(bool, Value)> {
    let out = run(cwd, args, None)?;
    let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    Some((out.status.success(), json))
}

/// 改动的工作目录：中心记着改动是从哪个目录交上来的，改动关了也记着。
/// `Err` 说为什么没有：`dir_gone`（目录没了）或 `dir_unknown`（交的时候没带
/// 目录，或者 `aigit show` 没成）。
pub fn change_dir(cwd: &Path, change: &str) -> Result<String, &'static str> {
    let shown = json(cwd, &["show", change, "--json"]).filter(|(ok, _)| *ok);
    let dir = shown
        .as_ref()
        .map_or(&Value::Null, |(_, shown)| &shown["dir"]);
    match (dir["path"].as_str(), dir["gone"].as_bool()) {
        (_, Some(true)) => Err("dir_gone"),
        (Some(path), _) => Ok(path.to_string()),
        (None, _) => Err("dir_unknown"),
    }
}

/// `aigit -C <dir> agent tell --key <key> <args…>`：经 aigit-agent 把话交给 `dir`
/// 里的 agent（或撤掉、确认）。没能运行是 `None`。
pub fn tell(
    cwd: &Path,
    dir: &str,
    key: &str,
    args: &[&str],
    input: Option<&[u8]>,
) -> Option<Output> {
    let head = ["-C", dir, "agent", "tell", "--key", key];
    run(cwd, &[&head[..], args].concat(), input)
}
