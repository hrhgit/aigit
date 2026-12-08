//! 运行 aigit：列出还开着的改动、它们的最新版本和工作目录，经 `aigit agent tell` 说话。

use crate::git::Repo;
use crate::{Result, err};
use aigit_plugin_kit::aigit;
use serde_json::Value;

/// 一个还开着、发过版本的改动。
#[derive(Debug, Clone)]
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
    /// 最近一次从哪个工作目录交上来：本机目录，或 `dir_gone`/`dir_remote`/`dir_unknown`。
    pub dir: std::result::Result<String, &'static str>,
}

/// 跑一条 `aigit --json`，没成就报 `aigit` 错。
fn run_json(repo: &Repo, args: &[&str]) -> Result<Value> {
    let all = [&["--json"], args].concat();
    let Some(out) = aigit::run(&repo.common_dir, &all, None) else {
        return err("aigit", "运行 aigit 失败");
    };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if !out.status.success() || v["ok"] != true {
        return err(
            "aigit",
            format!(
                "aigit {} 失败：{}{}",
                args.join(" "),
                v["message"].as_str().unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        );
    }
    Ok(v)
}

/// 所有还开着、发过版本的改动。
pub fn open_changes(repo: &Repo) -> Result<Vec<OpenChange>> {
    let ls = run_json(repo, &["ls"])?;
    let mut res = Vec::new();
    for c in ls["changes"].as_array().into_iter().flatten() {
        if c["state"] != "open" || c["versions"].as_u64() == Some(0) {
            continue;
        }
        let Some(id) = c["id"].as_str() else { continue };
        let show = run_json(repo, &["show", id])?;
        let v = &show["version"];
        let (Some(commit), Some(base)) = (v["commit"].as_str(), v["base"].as_str()) else {
            continue;
        };
        // 最新一版已经落地且未撤回的改动，内容已在主干上（只是工作目录还没来得及关），
        // 不再当成未落地的在途改动去和主干比。
        let already_landed = show["landed"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|l| l["version"].as_str() == Some(commit) && l["reverted"].is_null());
        if already_landed {
            continue;
        }
        let origin = show["all_versions"]
            .as_array()
            .into_iter()
            .flatten()
            .min_by_key(|v| v["seq"].as_i64().unwrap_or(i64::MAX))
            .and_then(|v| v["base"].as_str())
            .unwrap_or(base);
        res.push(OpenChange {
            id: id.to_string(),
            title: c["title"].as_str().unwrap_or("").to_string(),
            commit: commit.to_string(),
            base: base.to_string(),
            origin: origin.to_string(),
            created: v["created"].as_i64().unwrap_or(0),
            dir: aigit::parse_change_dir(&show["dir"]),
        });
    }
    Ok(res)
}

/// 一句要交给目录里的 agent 的话：看的是哪一版（`--version`），是不是要办的事，挂在哪些文件上。
pub struct Words<'a> {
    pub text: &'a str,
    pub version: &'a str,
    pub todo: bool,
    pub paths: &'a [String],
}

/// 经 `aigit -C <目录> agent tell --key <key>` 把话交给目录里的 agent；`words` 是 `None` 时撤掉。
/// 失败时区分 `no_agent`（未安装 `aigit-agent`）与 `tell_failed`。
pub fn tell(
    repo: &Repo,
    dir: &str,
    key: &str,
    words: Option<Words>,
) -> std::result::Result<(), &'static str> {
    let mut args = vec![];
    match words {
        Some(w) => {
            if w.todo {
                args.push("--todo");
            }
            for p in w.paths {
                args.extend(["--path", p]);
            }
            args.extend(["--text", w.text, "--version", w.version]);
        }
        None => args.push("--clear"),
    }
    aigit::tell_result(&repo.common_dir, dir, key, &args, None)
}

/// 本机已知还存在的工作目录（`aigit dirs --json`），供损坏恢复兜底清理旧键。
pub fn known_dirs(repo: &Repo) -> Vec<String> {
    let Some((true, v)) = aigit::json(&repo.common_dir, &["dirs", "--json"]) else {
        return vec![];
    };
    v["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["gone"] != true)
        .filter_map(|d| {
            d["path"]
                .as_str()
                .or_else(|| d["dir"].as_str())
                .map(str::to_string)
        })
        .collect()
}

/// 查 `aigit agent status --json` 里仍挂着本插件键的 `(dir, key)` 列表，供状态文件损坏恢复时清理孤儿 `--todo`。
pub fn agent_held_keys(repo: &Repo, prefix: &str) -> Vec<(String, String)> {
    let Some((true, v)) = aigit::json(&repo.common_dir, &["agent", "status", "--json"]) else {
        return vec![];
    };
    let matches_key = |k: &str| k == prefix || k.starts_with(&format!("{prefix}:"));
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
        let dir = d["dir"].as_str().or_else(|| d["path"].as_str());
        collect(d["held"].as_array(), dir, &mut found);
    }
    found
}
