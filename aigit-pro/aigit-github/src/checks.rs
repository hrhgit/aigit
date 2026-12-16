//! 同一提交上按检查名及应用号取最新运行。必须全部结束且成功才可推进主干。
use crate::{Binding, api};
use aigit_plugin_kit::{Result, err, git::Git};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct Request {
    protocol: u32,
    op: String,
    commit: String,
    branch: String,
    remote: String,
    published: bool,
}

pub fn check(git: &Git, request: Request) -> Result<Value> {
    if request.protocol != 1 || request.op != "check" {
        return err("protocol", "需要 multi-facts v1 check");
    }
    let config = Binding::load(git)?;
    if config.remote != request.remote
        || config.branch != request.branch
        || config.checks.is_empty()
    {
        return err(
            "config",
            "当前远端、主分支或检查列表与 GitHub 登记不符，请重新执行 aigit github setup",
        );
    }
    config.verify_remote(git)?;
    let result = if request.published {
        inspect(&config, &request.commit)?
    } else {
        json!({"commit":request.commit,"decision":"publish","detail":"等待 GitHub 创建检查"})
    };
    Ok(json!({"ok":true,"protocol":1,"op":"check","result":result}))
}

pub fn inspect(config: &Binding, commit: &str) -> Result<Value> {
    if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|c| c.is_ascii_hexdigit()) {
        return err("usage", "需要完整提交号");
    }
    let path = format!(
        "repos/{}/commits/{commit}/check-runs?per_page=100&filter=all",
        config.repo
    );
    let pages = api::pages(&path)?;
    let mut latest: BTreeMap<&str, &Value> = BTreeMap::new();
    for page in &pages {
        for run in page["check_runs"].as_array().into_iter().flatten() {
            if run["head_sha"] != commit || config.app_id.is_some_and(|id| run["app"]["id"] != id) {
                continue;
            }
            let Some(name) = run["name"].as_str() else {
                continue;
            };
            let Some(id) = run["id"].as_u64() else {
                continue;
            };
            if latest
                .get(name)
                .is_none_or(|old| old["id"].as_u64() < Some(id))
            {
                latest.insert(name, run);
            }
        }
    }
    let mut results = Vec::new();
    let mut pending = Vec::new();
    let mut failed = Vec::new();
    for name in &config.checks {
        let run = latest.get(name.as_str()).copied().unwrap_or(&Value::Null);
        if run["status"] != "completed" {
            pending.push(name.as_str());
        } else if run["conclusion"] != "success" {
            failed.push(name.as_str());
        }
        results.push(
            json!({"name":name,"id":run["id"],"app_id":run["app"]["id"],"url":run["html_url"],
            "status":run["status"],"conclusion":run["conclusion"]}),
        );
    }
    let (decision, detail) = if !failed.is_empty() {
        ("failed", format!("未通过 {}", failed.join("、")))
    } else if !pending.is_empty() {
        ("pending", format!("等待 {}", pending.join("、")))
    } else {
        ("passed", format!("已通过 {}", config.checks.join("、")))
    };
    Ok(json!({"commit":commit,"decision":decision,"detail":detail,"checks":results}))
}
