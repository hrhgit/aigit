//! Inspect a detached commit without settling main or dispatching a repair.

use crate::bisect::UnitProbe;
use crate::config::Config;
use crate::git::Repo;
use crate::item::{Verdict, extract_items};
use crate::state::StateDb;
use crate::{Result, err};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct Request {
    version: u64,
    commit: String,
    block: String,
    keys: Vec<String>,
}

#[derive(Serialize)]
pub struct Report {
    ok: bool,
    complete: bool,
    verdicts: BTreeMap<String, Verdict>,
    new: Vec<Finding>,
}

#[derive(Serialize)]
struct Finding {
    key: String,
    kind: &'static str,
    name: String,
    path: Option<String>,
}

pub fn run(repo: &Repo, request: Request) -> Result<Report> {
    if request.version != 1 {
        return err("protocol", "judge 只支持版本 1");
    }
    if !matches!(request.commit.len(), 40 | 64)
        || !request.commit.bytes().all(|b| b.is_ascii_hexdigit())
        || repo.commit(&request.commit)?.as_deref() != Some(&request.commit)
    {
        return err("bad_commit", "judge 需要本地已有的完整提交号");
    }
    if request.keys.iter().any(|key| !key.starts_with("compile:")) {
        return err("judge_kind", "当前只能判编译条目");
    }
    let config = Config::load(repo)?;
    if config.receives() {
        return err("remote_runner", "主干测试由另一台机器运行");
    }
    let rows = StateDb::open_if_exists(&repo.state_dir)?
        .map(|db| db.list_block_failures(&request.block))
        .transpose()?
        .unwrap_or_default();
    let known: BTreeMap<_, _> = rows.iter().map(|row| (&row.item_key, &row.item)).collect();
    let Some(outcome) = UnitProbe::observe_compile(repo, &request.block, &request.commit)? else {
        return err(
            "judge_block",
            format!("没有配置 {} 的快速编译", request.block),
        );
    };
    let observed: BTreeMap<_, _> = extract_items(&outcome)
        .into_iter()
        .map(|item| (item.key(), item))
        .collect();
    let verdicts = request
        .keys
        .into_iter()
        .map(|key| {
            let verdict = match known.get(&key) {
                Some(item) => item.judge(&outcome),
                None if observed.contains_key(&key) => Verdict::Bad,
                None if outcome.passed => Verdict::Good,
                None => Verdict::Unknown,
            };
            (key, verdict)
        })
        .collect();
    let new = observed
        .into_iter()
        .filter(|(key, _)| !known.contains_key(key))
        .map(|(key, item)| Finding {
            key,
            kind: item.kind_str(),
            name: item.display_name(&request.block),
            path: item.path().map(str::to_string),
        })
        .collect();
    Ok(Report {
        ok: true,
        complete: !outcome.timed_out && !outcome.not_run,
        verdicts,
        new,
    })
}
