//! 跑 aigit（共用的 `aigit_plugin_kit::aigit`）：找改动的工作目录，经 `aigit agent tell` 交话。

use crate::git::Repo;
use aigit_plugin_kit::aigit;
use serde_json::Value;

/// 夹带那一条的键。为撑过上限插的话一个文件一个键：`aigit-bigfile:split:<路径>`。
pub const KEY: &str = "aigit-bigfile";

pub fn split_key(path: &str) -> String {
    format!("{KEY}:split:{path}")
}

/// 改动的工作目录：中心记着这个改动是从哪个目录交上来的。目录没了、在别的机器上或者不知道，是 `None`。
pub fn dir_of(repo: &Repo, change: &str) -> Option<String> {
    aigit::change_dir(&repo.common_dir, change).ok()
}

/// 交一句话，说交上了没有。
pub fn tell(repo: &Repo, dir: &str, key: &str, todo: bool, paths: &[String], text: &str) -> bool {
    let mut args: Vec<&str> = vec![];
    if todo {
        args.push("--todo");
    }
    for path in paths {
        args.extend(["--path", path]);
    }
    args.extend(["--text", text]);
    let Some(out) = aigit::tell(&repo.common_dir, dir, key, &args, None) else {
        return false;
    };
    let json: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    out.status.success() && json["ok"] == true
}

/// 撤掉一句话。没装 aigit-agent 时没什么可撤的，不管结果。
pub fn clear(repo: &Repo, dir: &str, key: &str) {
    let _ = aigit::tell(&repo.common_dir, dir, key, &["--clear"], None);
}
