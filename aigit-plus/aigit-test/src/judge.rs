//! Inspect a detached commit without settling main or dispatching a repair.

mod cases;

use crate::bisect::UnitProbe;
use crate::git::Repo;
use crate::item::{Verdict, extract_items};
use crate::runner::RunOutcome;
use crate::{Result, err};
use aigit_plugin_kit::diagnostics::review::Test;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
pub struct Request {
    version: u64,
    commit: String,
    seen: String,
    base: String,
    block: String,
    keys: Vec<String>,
    #[serde(default)]
    tests: Vec<Test>,
}

#[derive(Serialize)]
pub struct Report {
    ok: bool,
    complete: bool,
    reproduced: BTreeSet<String>,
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

fn observe(repo: &Repo, block: &str, commit: &str) -> Result<RunOutcome> {
    UnitProbe::observe_compile(repo, block, commit)?
        .ok_or_else(|| crate::Error::new("judge_block", format!("没有配置 {block} 的快速编译")))
}

pub fn run(repo: &Repo, request: Request) -> Result<Report> {
    if request.version != 1 {
        return err("protocol", "judge 只支持版本 1");
    }
    for commit in [&request.commit, &request.seen, &request.base] {
        if !matches!(commit.len(), 40 | 64)
            || !commit.bytes().all(|b| b.is_ascii_hexdigit())
            || repo.commit(commit)?.as_ref() != Some(commit)
        {
            return err("bad_commit", "judge 需要本地已有的完整提交号");
        }
    }
    let cases = cases::items(&request)?;
    let block = if cases.is_empty() {
        request.block.as_str()
    } else {
        "@all"
    };
    let seen = observe(repo, block, &request.seen)?;
    let base = if request.base == request.seen {
        &seen
    } else {
        &observe(repo, block, &request.base)?
    };
    let outcome = observe(repo, block, &request.commit)?;
    let complete = [&seen, base, &outcome]
        .iter()
        .all(|run| !run.timed_out && !run.not_run);
    let known: BTreeMap<_, _> = extract_items(&seen)
        .into_iter()
        .map(|item| (item.key(), item))
        .collect();
    let baseline: BTreeSet<_> = extract_items(base)
        .into_iter()
        .map(|item| item.key())
        .collect();
    let observed: BTreeMap<_, _> = extract_items(&outcome)
        .into_iter()
        .map(|item| (item.key(), item))
        .collect();
    let reproduced = request
        .keys
        .iter()
        .filter(|key| known.contains_key(*key))
        .cloned()
        .collect();
    let verdicts = request
        .keys
        .iter()
        .filter(|key| key.starts_with("compile:"))
        .cloned()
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
        .filter(|(key, _)| !baseline.contains(key))
        .map(|(key, item)| Finding {
            key,
            kind: item.kind_str(),
            name: item.display_name(&request.block),
            path: item.path().map(str::to_string),
        })
        .collect();
    let mut report = Report {
        ok: true,
        complete,
        reproduced,
        verdicts,
        new,
    };
    cases::check(repo, &request, cases, &mut report)?;
    Ok(report)
}
