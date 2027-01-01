//! 工作目录占用与交接。缓存条目的读写锁另由 fsutil 管理。

use super::{command, json, output_result};
use crate::fsutil::{self, FileLock};
use crate::{Error, Result};
use serde_json::Value;
use std::borrow::Cow;
use std::path::Path;

/// `aigit-run` 的占位只让主干暂缓并入工作目录。自动落地可照常排队，不能替测试放开这个键。
/// 见 docs/plus/run.md。
const RUN_HOLD_PREFIX: &str = "aigit-run-";

pub fn is_run_hold(key: &str) -> bool {
    key.strip_prefix(RUN_HOLD_PREFIX)
        .is_some_and(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// 占位写入者和移走缓存的一方共用命令行的工作目录锁。只试一次，
/// 避免持有清理锁等另一个正在操作工作目录的命令。拿到后还要重新查占位。
pub fn try_worktree_lock(gitdir: &Path) -> Result<Option<FileLock>> {
    Ok(fsutil::try_lock_in_existing_dir(
        &gitdir.join("aigit-work.lock"),
    )?)
}

/// 询问一个工作目录是否正被 `aigit hold` 占着。
pub fn is_worktree_held(worktree: &Path) -> Result<bool> {
    let mut cmd = command(worktree);
    cmd.args(["hold", "--list", "--json"]);
    let out = output_result(&mut cmd, None)?;
    let val: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if out.code == 0 && val["ok"] == true {
        return val["held"].as_bool().ok_or_else(|| {
            Error::new(
                "aigit",
                format!(
                    "工作目录 {} 的占位结果缺少布尔字段 held",
                    worktree.display()
                ),
            )
        });
    }
    let msg = val["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| out.stderr.trim().to_string());
    Err(Error::new(
        "aigit",
        format!(
            "查询工作目录 {} 的占位失败：{}",
            worktree.display(),
            if msg.is_empty() {
                "退出码非 0"
            } else {
                &msg
            }
        ),
    ))
}

/// 占着工作目录 `dir` 一阵（`aigit -C <dir> hold <key> --for <秒>`）：这期间主干的
/// 新内容不自动并进来，到时自动放开；`secs` 是 `None` 时放开这个 key 的占用
/// （`aigit -C <dir> hold --release <key>`）。后台命令、构建、测试在用目录时用它，不用自己起进程占锁。回答有
/// `held`、`holds`（每项 `key`、`until`、`left`）。
pub fn hold(dir: &Path, key: &str, secs: Option<u64>) -> Result<Value> {
    let secs = secs.map(|secs| secs.to_string());
    let mut args = vec!["hold"];
    match &secs {
        Some(secs) => args.extend([key, "--for", secs.as_str()]),
        None => args.extend(["--release", key]),
    }
    args.push("--json");
    match json(dir, &args) {
        Some((true, value)) if crate::center::is_ok_response(&value) => Ok(value),
        Some((_, value)) => {
            let code: Cow<'static, str> = value["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| Cow::Owned(s.to_string()))
                .unwrap_or(Cow::Borrowed("aigit"));
            let message = value["message"].as_str().unwrap_or("aigit hold 没有成功");
            crate::err(code, message.to_string())
        }
        None => crate::err("aigit", "没能运行 aigit hold"),
    }
}
