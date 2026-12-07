//! 跑 aigit：找改动的工作目录（`aigit show --json`），经 `aigit agent tell` 交话。

use crate::git::Repo;
use serde_json::Value;
use std::ffi::OsString;
use std::process::{Command, Stdio};

/// 夹带那一条的键。为撑过上限插的话一个文件一个键：`aigit-bigfile:split:<路径>`。
pub const KEY: &str = "aigit-bigfile";

pub fn split_key(path: &str) -> String {
    format!("{KEY}:split:{path}")
}

/// 叫起我们的那个 aigit；没有就用 PATH 上的。
pub fn exe() -> OsString {
    match std::env::var_os("AIGIT_EXE") {
        Some(v) if !v.is_empty() => v,
        _ => OsString::from("aigit"),
    }
}

fn run(repo: &Repo, args: &[&str]) -> Option<(bool, Value, String)> {
    let out = Command::new(exe())
        .args(args)
        .current_dir(&repo.common_dir)
        .env_remove("GIT_DIR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    let json = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Some((out.status.success(), json, text))
}

/// 改动的工作目录：中心记着这个改动是从哪个目录交上来的。目录没了、或者不知道，是 `None`。
pub fn dir_of(repo: &Repo, change: &str) -> Option<String> {
    let (ok, json, _) = run(repo, &["show", change, "--json"])?;
    if !ok || json["dir"]["gone"] == true {
        return None;
    }
    json["dir"]["path"].as_str().map(str::to_string)
}

/// 交一句话。交上了是 `Ok`，交不上给原因。
pub fn tell(repo: &Repo, dir: &str, key: &str, interrupt: bool, text: &str) -> Result<(), String> {
    let mut args = vec!["agent", "tell", "--dir", dir, "--key", key];
    if interrupt {
        args.push("--interrupt");
    }
    args.extend(["--text", text]);
    match run(repo, &args) {
        Some((true, json, _)) if json["ok"] == true => Ok(()),
        Some((_, _, said)) => Err(said.trim().to_string()),
        None => Err("没能运行 aigit".to_string()),
    }
}

/// 撤掉一句话。没装 aigit-agent 时没什么可撤的，不管结果。
pub fn clear(repo: &Repo, dir: &str, key: &str) {
    let _ = run(
        repo,
        &["agent", "tell", "--dir", dir, "--key", key, "--clear"],
    );
}
