//! Running `aigit` and `git`: `aigit` calls go through `aigit_plugin_kit::center`,
//! and `git` calls go through `aigit_plugin_kit::git` (preferring explicit
//! `--git-dir` / `--work-tree` via [`git_at`] / [`git_code_at`]).

pub use aigit_plugin_kit::git::{MAIN_REF, RepoDirs};
use std::path::Path;

/// 过渡别名：`aigit-agent` 调 `aigit` 统一只走 `aigit_plugin_kit::center::Client`。
/// 留此别名仅为让并发改动中的 `hook.rs` 等调用方本轮免改；下一轮收口后直接引用
/// `aigit_plugin_kit::center::Client` 并删掉此别名。
pub type Aigit = aigit_plugin_kit::center::Client;

/// `git` in `dir`; the standard output, trimmed at the end.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = aigit_plugin_kit::git::command(dir);
    cmd.args(args);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    if out.code != 0 {
        return Err(out.stderr.trim().to_string());
    }
    Ok(out.text())
}

/// `git` in `dir`, returning exit code `0 | 1` and stdout.
pub fn git_code(dir: &Path, args: &[&str]) -> Result<(i32, String), String> {
    let mut cmd = aigit_plugin_kit::git::command(dir);
    cmd.args(args);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    match out.code {
        code @ (0 | 1) => Ok((code, out.text())),
        _ => Err(out.stderr.trim().to_string()),
    }
}

/// `git` bound to discovered [`RepoDirs`] with explicit `--git-dir` / `--work-tree`.
pub fn git_at(dirs: &RepoDirs, args: &[&str]) -> Result<String, String> {
    let mut cmd = aigit_plugin_kit::git::command_for(dirs);
    cmd.args(args);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    if out.code != 0 {
        return Err(out.stderr.trim().to_string());
    }
    Ok(out.text())
}

/// The same as [`git_at`], for commands whose exit code 1 says something
/// (`merge-tree` found conflicts): the exit code and the standard output.
pub fn git_code_at(dirs: &RepoDirs, args: &[&str]) -> Result<(i32, String), String> {
    let mut cmd = aigit_plugin_kit::git::command_for(dirs);
    cmd.args(args);
    let out = aigit_plugin_kit::git::output(&mut cmd, None).map_err(|e| e.message)?;
    match out.code {
        code @ (0 | 1) => Ok((code, out.text())),
        _ => Err(out.stderr.trim().to_string()),
    }
}

/// Seconds since the epoch.
pub fn now() -> u64 {
    u64::try_from(aigit_plugin_kit::now()).unwrap_or(0)
}
