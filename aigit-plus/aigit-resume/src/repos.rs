//! 管哪些仓库，记在用户的全局 git 配置里，和 `git maintenance` 的 `maintenance.repo` 一样。
use aigit_plugin_kit::{Result, err};
use std::path::{Path, PathBuf};
use std::process::Command;

const KEY: &str = "aigit-resume.repo";

/// 没有这一项时答 `None`。
fn git(args: &[&str]) -> Result<Option<String>> {
    let out = Command::new("git")
        .args(["config", "--global"])
        .args(args)
        .output()?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
        Some(1 | 5) => Ok(None),
        _ => err(
            "git",
            format!(
                "读写全局 git 配置失败：{}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ),
    }
}

pub fn list() -> Result<Vec<PathBuf>> {
    let text = git(&["-z", "--get-all", KEY])?.unwrap_or_default();
    Ok(text
        .split_terminator('\0')
        .map(PathBuf::from)
        .collect::<Vec<_>>())
}

pub fn set(dir: &Path, on: bool) -> Result<bool> {
    let known = list()?.iter().any(|d| d == dir);
    if known == on {
        return Ok(false);
    }
    let dir = dir.to_string_lossy();
    if on {
        git(&["--add", KEY, &dir])?;
    } else {
        git(&["--fixed-value", "--unset-all", KEY, &dir])?;
    }
    Ok(true)
}

/// 隔多少秒核对一次。
pub fn interval() -> Result<u64> {
    let Some(text) = git(&["--get", "aigit-resume.interval"])? else {
        return Ok(60);
    };
    match text.trim().parse() {
        Ok(n) if n > 0 => Ok(n),
        _ => err("config", "aigit-resume.interval 要是大于 0 的秒数"),
    }
}
