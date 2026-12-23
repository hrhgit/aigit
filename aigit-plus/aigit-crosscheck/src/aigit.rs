//! 运行 aigit：列出还开着的改动、它们的最新版本和工作目录，经 `aigit agent tell` 说话。

use crate::Result;
use crate::git::Repo;
use crate::locks;
use aigit_plugin_kit::aigit;
use serde_json::Value;
use std::path::Path;

/// 一个还开着、发过版本的改动。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenChange {
    pub id: String,
    pub title: String,
    /// 最新一版的提交。
    pub commit: String,
    /// 它的基线。
    pub base: String,
    /// 改动第一版的基线：工作目录后来跟上了主干，基线会往前走，这个不变。
    pub origin: String,
    /// 最新一版是什么时候记下的。
    pub created: i64,
    /// 最近一次从哪个工作目录交上来：本机目录，或 `dir_gone`（目录已删但改动仍开着，如排队中受
    /// `expect.queued: false` 保留或撤回重开且原目录已删）/`dir_remote`/`dir_unknown`。
    pub dir: std::result::Result<String, &'static str>,
    /// 来源目录路径（本机、远端或已删只要中心记着都有），用于向别的目录展示名字。
    pub dir_path: Option<String>,
}

/// 所有还开着、发过版本的改动：一次 `changes` 问完，不逐个 `show`。
pub fn open_changes(repo: &Repo) -> Result<Vec<OpenChange>> {
    Ok(snapshot(repo)?.1)
}

/// 主干和在途改动取自同一次中心读取，避免把落地前的版本配到落地后的主干上。
pub(crate) fn snapshot(repo: &Repo) -> Result<(Option<String>, Vec<OpenChange>)> {
    let resp = match aigit_plugin_kit::center::changes_open(&repo.common_dir, false) {
        Ok(resp) => resp,
        // 尚未建中心的普通 Git 仓库允许手动查到空结果。
        Err(e) if e.is_code("not_initialized") && repo.main_commit()?.is_none() => {
            return Ok((None, Vec::new()));
        }
        Err(e) => {
            return crate::err(
                "aigit",
                format!("aigit request changes 失败：{}", e.message),
            );
        }
    };
    let (Some(main), Some(items)) = (resp.get("main"), resp["changes"].as_array()) else {
        return crate::err("aigit", "aigit request changes 缺少主干或改动列表");
    };
    let mut res = Vec::new();
    for item in items {
        // 最新一版已经落地且未撤回的改动，内容已在主干上（只是工作目录还没来得及关），
        // 不再当成未落地的在途改动去和主干比。
        if item["ok"] != true || item["latest_landed"] == true {
            continue;
        }
        let v = &item["latest"];
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let (Some(commit), Some(base)) = (v["commit"].as_str(), v["base"].as_str()) else {
            continue;
        };
        res.push(OpenChange {
            id: id.to_string(),
            title: item["title"].as_str().unwrap_or("").to_string(),
            commit: commit.to_string(),
            base: base.to_string(),
            origin: item["first_base"].as_str().unwrap_or(base).to_string(),
            created: v["created"].as_i64().unwrap_or(0),
            dir: aigit::parse_change_dir(&item["dir"]),
            dir_path: item["dir"]["path"].as_str().map(str::to_string),
        });
    }
    Ok((main.as_str().map(str::to_owned), res))
}

/// 一句要交给目录里的 agent 的话：看的是哪一版（`--version`），是不是要办的事，挂在哪些文件上。
pub struct Words<'a> {
    pub text: &'a str,
    pub version: &'a str,
    pub todo: bool,
    pub paths: &'a [String],
}

/// 经 `aigit -C <目录> agent tell --key <key>` 把话交给目录里的 agent（路径经 `--paths-from -`
/// 标准输入传入）；`words` 是 `None` 时撤掉。失败时区分 `no_agent`、`no_paths` 与 `tell_failed`。
/// 调用方通过 `held_locks` 显式传入当前实际持有的锁路径，经 `AIGIT_LOCKS` 传给子进程。
pub fn tell(
    repo: &Repo,
    held_locks: &[&Path],
    dir: &str,
    key: &str,
    words: Option<Words>,
) -> std::result::Result<(), &'static str> {
    let Ok(child_locks) = locks::child_locks_env(held_locks) else {
        return Err("tell_failed");
    };
    let action = match words {
        Some(w) => aigit::TellAction::Say {
            to: aigit_plugin_kit::tell::TellRecipient::Responsible,
            text: w.text,
            todo: w.todo,
            paths: w.paths,
            version: Some(w.version),
            main: None,
        },
        None => aigit::TellAction::Clear,
    };
    let report = aigit::send_tell_with(
        &repo.common_dir,
        &aigit::TellReq {
            target: aigit::TellTarget::LocalDir(dir),
            key,
            action,
        },
        |_, args, input| {
            let mut cmd = aigit::command(&repo.common_dir);
            if let Some(env) = &child_locks {
                cmd.env("AIGIT_LOCKS", env);
            }
            let out =
                aigit::output(cmd.args(args), input).ok_or_else(|| "没能运行 aigit".to_string())?;
            Ok(aigit::TellExec {
                ok: out.status.success(),
                stdout: out.stdout,
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        },
    );
    match report.outcome.held_reason() {
        None => Ok(()),
        Some(why) => Err(why),
    }
}

/// 查 `aigit agent status --json` 里仍挂着本插件键的 `(dir, key)` 列表，供状态文件损坏恢复时清理孤儿 `--todo`。
pub fn agent_held_keys(repo: &Repo, held_locks: &[&Path], prefix: &str) -> Vec<(String, String)> {
    let Ok(mut cmd) = locks::command_with_locks(repo, held_locks) else {
        return vec![];
    };
    let Some(v) = aigit::output(cmd.args(["agent", "status", "--json"]), None)
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
    else {
        return vec![];
    };
    let matches_key = |k: &str| k.starts_with(prefix);
    let mut found = Vec::new();
    let collect = |items: Option<&Vec<Value>>, fallback_dir: Option<&str>, out: &mut Vec<_>| {
        for h in items.into_iter().flatten() {
            let Some(key) = h["key"].as_str().filter(|k| matches_key(k)) else {
                continue;
            };
            let Some(dir) = h["dir"].as_str().or(fallback_dir) else {
                continue;
            };
            let pair = (dir.to_string(), key.to_string());
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
    };
    collect(v["held"].as_array(), None, &mut found);
    for d in v["dirs"].as_array().into_iter().flatten() {
        collect(d["held"].as_array(), d["dir"].as_str(), &mut found);
    }
    found
}
