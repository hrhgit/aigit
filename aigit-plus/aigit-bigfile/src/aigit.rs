//! 跑 aigit（共用的 `aigit_plugin_kit::aigit`）：找改动的工作目录、列在途改动、经 `aigit agent tell` 交话。

use crate::git::Repo;
use aigit_plugin_kit::aigit;
use serde_json::Value;

/// 过渡兼容旧版单键；新版按文件拆成 `aigit-bigfile:notice:<路径>` 与 `aigit-bigfile:split:<路径>`。
pub const KEY: &str = "aigit-bigfile";

pub fn notice_key(path: &str) -> String {
    format!("{KEY}:notice:{path}")
}

pub fn split_key(path: &str) -> String {
    format!("{KEY}:split:{path}")
}

/// 一个还开着、有未落地版本的改动。
#[derive(Debug, Clone)]
pub struct OpenChange {
    pub id: String,
    pub version: String,
    pub base: String,
}

fn run_json(repo: &Repo, args: &[&str]) -> Option<Value> {
    let all = [&["--json"], args].concat();
    let out = aigit::run(&repo.common_dir, &all, None)?;
    if !out.status.success() {
        return None;
    }
    let v: Value = serde_json::from_slice(&out.stdout).ok()?;
    (v["ok"] == true).then_some(v)
}

/// 查一个改动最新一版的 `(version, base)`；查不到时是 `None`。
pub fn change_version(repo: &Repo, change: &str) -> Option<(String, String)> {
    let show = run_json(repo, &["show", change])?;
    let v = &show["version"];
    Some((v["commit"].as_str()?.into(), v["base"].as_str()?.into()))
}

/// 从中心列出所有还开着且最新版本尚未落地的改动；调用失败时给 `None`（调用方退回状态缓存）。
pub fn open_changes(repo: &Repo) -> Option<Vec<OpenChange>> {
    let ls = run_json(repo, &["ls"])?;
    let mut res = Vec::new();
    for c in ls["changes"].as_array()? {
        if c["state"] != "open" {
            continue;
        }
        let Some(id) = c["id"].as_str() else { continue };
        let Some(show) = run_json(repo, &["show", id]) else {
            continue;
        };
        let v = &show["version"];
        let (Some(version), Some(base)) = (v["commit"].as_str(), v["base"].as_str()) else {
            continue;
        };
        let already_landed = show["landed"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| l["version"].as_str() == Some(version) && l["reverted"].is_null());
        if already_landed {
            continue;
        }
        res.push(OpenChange {
            id: id.into(),
            version: version.into(),
            base: base.into(),
        });
    }
    Some(res)
}

/// 从中心读 `seq > since` 的历史事件（最多 `limit` 条），供状态文件损坏时静默重放恢复。
pub fn events_since(repo: &Repo, since: i64, limit: usize) -> Option<Vec<Value>> {
    let since_s = since.to_string();
    let limit_s = limit.to_string();
    let v = run_json(repo, &["events", "--since", &since_s, "--limit", &limit_s])?;
    Some(v["events"].as_array().cloned().unwrap_or_default())
}

/// 改动的工作目录：区分本机目录、`dir_gone`、`dir_remote`、`dir_unknown`。
pub fn dir_of(repo: &Repo, change: &str) -> std::result::Result<String, &'static str> {
    aigit::change_dir(&repo.common_dir, change)
}

/// 交一句话；失败时区分 `no_agent` 与 `tell_failed`。
pub fn tell(
    repo: &Repo,
    dir: &str,
    key: &str,
    todo: bool,
    paths: &[String],
    text: &str,
) -> std::result::Result<(), &'static str> {
    let mut args: Vec<&str> = vec![];
    if todo {
        args.push("--todo");
    }
    for path in paths {
        args.extend(["--path", path]);
    }
    args.extend(["--text", text]);
    aigit::tell_result(&repo.common_dir, dir, key, &args, None)
}

/// 撤掉一句话。没装 aigit-agent 时没什么可撤的，不管结果。
pub fn clear(repo: &Repo, dir: &str, key: &str) {
    let _ = aigit::tell(&repo.common_dir, dir, key, &["--clear"], None);
}
