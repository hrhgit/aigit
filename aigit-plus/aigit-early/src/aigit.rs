//! 运行 aigit：列出还开着的改动、它们的最新版本和工作目录，经 `aigit agent tell` 说话。

use crate::git::Repo;
use crate::{EarlyError, Result, err};
use serde_json::Value;
use std::ffi::OsString;
use std::process::{Command, Stdio};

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

/// 用叫起我们的那个 aigit（`AIGIT_EXE`），没有就用 PATH 上的。
pub fn aigit_exe() -> OsString {
    match std::env::var_os("AIGIT_EXE") {
        Some(v) if !v.is_empty() => v,
        _ => OsString::from("aigit"),
    }
}

fn run_json(repo: &Repo, args: &[&str]) -> Result<Value> {
    let out = Command::new(aigit_exe())
        .arg("--json")
        .args(args)
        .current_dir(&repo.common_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| EarlyError::new("aigit", format!("运行 aigit 失败：{e}")))?;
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

/// 经 `aigit agent tell` 把话交给目录里的 agent；`text` 是 `None` 时撤掉。成功时是 true。
pub fn tell(repo: &Repo, dir: &str, text: Option<&str>, interrupt: bool) -> bool {
    let mut c = Command::new(aigit_exe());
    c.args(["agent", "tell", "--dir", dir, "--key", "aigit-early"]);
    match text {
        Some(t) => {
            if interrupt {
                c.arg("--interrupt");
            }
            c.args(["--text", t]);
        }
        None => {
            c.arg("--clear");
        }
    }
    c.current_dir(&repo.common_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
