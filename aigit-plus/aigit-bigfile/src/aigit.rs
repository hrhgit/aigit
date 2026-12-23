//! 跑 aigit（共用的 `aigit_plugin_kit::aigit`）：找改动的工作目录、列在途改动、经 `aigit agent tell` 交话。

use crate::git::Repo;
use aigit_plugin_kit::aigit;
use serde_json::Value;

const KEY_PREFIX: &str = "aigit-bigfile";

pub fn notice_key(path: &str) -> String {
    format!("{KEY_PREFIX}:notice:{path}")
}

pub fn split_key(path: &str) -> String {
    format!("{KEY_PREFIX}:split:{path}")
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

/// 从中心列出所有还开着且最新版本尚未落地的改动（一次 `changes`，不逐个 `show`）；
/// 调用失败时给 `None`（调用方退回状态缓存）。
pub fn open_changes(repo: &Repo) -> Option<Vec<OpenChange>> {
    let resp = aigit_plugin_kit::center::changes_open(&repo.common_dir, false).ok()?;
    let mut res = Vec::new();
    for item in resp["changes"].as_array()? {
        // 最新一版已经落地且没撤回的，内容已在主干上。
        if item["ok"] != true || item["latest_landed"] == true {
            continue;
        }
        let (Some(id), v) = (item["id"].as_str(), &item["latest"]) else {
            continue;
        };
        let (Some(version), Some(base)) = (v["commit"].as_str(), v["base"].as_str()) else {
            continue;
        };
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
    let mut v = run_json(repo, &["events", "--since", &since_s, "--limit", &limit_s])?;
    let events = v["events"].as_array_mut().map(std::mem::take);
    Some(events.unwrap_or_default())
}

/// 改动的工作目录：区分本机目录、`dir_gone`、`dir_remote`、`dir_unknown`。
pub fn dir_of(repo: &Repo, change: &str) -> std::result::Result<String, &'static str> {
    aigit::change_dir(&repo.common_dir, change)
}

/// 交一句话（路径经 `--paths-from -` 标准输入传入）；失败时区分 `no_agent`、`no_paths` 与 `tell_failed`。
pub fn tell(
    repo: &Repo,
    dir: &str,
    key: &str,
    todo: bool,
    paths: &[String],
    text: &str,
) -> std::result::Result<(), &'static str> {
    let report = aigit::send_tell(
        &repo.common_dir,
        &aigit::TellReq {
            target: aigit::TellTarget::LocalDir(dir),
            key,
            action: aigit::TellAction::Say {
                to: aigit_plugin_kit::tell::TellRecipient::Responsible,
                text,
                todo,
                paths,
                version: None,
                main: None,
            },
        },
    );
    match report.outcome.held_reason() {
        None => Ok(()),
        Some(why) => Err(why),
    }
}

/// 撤掉一句话。没装 aigit-agent 时没什么可撤的，不管结果。
pub fn clear(repo: &Repo, dir: &str, key: &str) {
    let _ = aigit::send_tell(
        &repo.common_dir,
        &aigit::TellReq {
            target: aigit::TellTarget::LocalDir(dir),
            key,
            action: aigit::TellAction::Clear,
        },
    );
}
