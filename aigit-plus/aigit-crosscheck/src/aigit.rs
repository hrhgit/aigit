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
    /// 最近一次从哪个工作目录交上来（`show` 的 `dir`）；目录没了或看不出是 `None`。
    pub dir: Option<String>,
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
        if c["state"] != "open" {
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
            dir: match &show["dir"] {
                d if d["gone"] == false => d["path"].as_str().map(str::to_string),
                _ => None,
            },
        });
    }
    Ok(res)
}

/// 从 `aigit test status --json` 读取结构化的失败归因提交（`failures[].culprit.commit` 与
/// `alarms[].culprit_commit`）；未装 `aigit-test` 或调用失败时返回空列表。
pub fn test_blamed_commits(repo: &Repo) -> Vec<String> {
    let Some(out) = aigit::run(&repo.common_dir, &["--json", "test", "status"], None) else {
        return vec![];
    };
    if !out.status.success() {
        return vec![];
    }
    let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) else {
        return vec![];
    };
    if v["ok"] != true {
        return vec![];
    }
    let mut commits = Vec::new();
    for f in v["failures"].as_array().into_iter().flatten() {
        if f["state"].as_str() == Some("failing")
            && let Some(c) = f["culprit"]["commit"].as_str()
        {
            commits.push(c.to_string());
        }
    }
    for a in v["alarms"].as_array().into_iter().flatten() {
        if a["kind"].as_str() == Some("failing")
            && let Some(c) = a["culprit_commit"].as_str()
        {
            commits.push(c.to_string());
        }
    }
    commits
}

/// 一句要交给目录里的 agent 的话：看的是哪一版（`--version`），是不是要办的事，挂在哪些文件上。
pub struct Words<'a> {
    pub text: &'a str,
    pub version: &'a str,
    pub todo: bool,
    pub paths: &'a [String],
}

/// 经 `aigit -C <目录> agent tell` 把话交给目录里的 agent；`words` 是 `None` 时撤掉。成功时是 true。
pub fn tell(repo: &Repo, dir: &str, words: Option<Words>) -> bool {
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
    let said = aigit::tell(&repo.common_dir, dir, "aigit-crosscheck", &args, None);
    said.is_some_and(|out| out.status.success())
}
