use aigit_plugin_kit::center::{Client, checked};
use aigit_plugin_kit::diagnostics::review::Test;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Error, Result, aigit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::state::Store;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct Check {
    pub block: String,
    pub key: String,
    pub name: String,
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<Test>,
}

pub fn failure_label(checks: &[Check]) -> &'static str {
    if checks.iter().any(|check| check.test.is_some()) {
        "测试失败"
    } else {
        "编译失败"
    }
}

#[derive(Clone, Deserialize)]
pub struct Failure {
    #[serde(flatten)]
    pub check: Check,
    pub kind: String,
    pub state: String,
    pub culprit: Option<String>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(default)]
    items: Vec<Failure>,
}

#[derive(Deserialize)]
pub struct Facts {
    pub main: String,
    pub last_tested: Option<String>,
    pub shared: Option<Runner>,
    failures: Vec<Block>,
}

#[derive(Deserialize)]
pub struct Runner {
    pub state: String,
}

impl Facts {
    pub fn read(client: &Client) -> Result<Self> {
        Ok(serde_json::from_value(client.json(&["test", "status"])?)?)
    }

    pub fn origins(&self) -> BTreeMap<&str, BTreeSet<Check>> {
        let mut sources = BTreeMap::<_, BTreeSet<_>>::new();
        for item in self.failures.iter().flat_map(|block| &block.items) {
            if (item.kind == "compile" || item.kind == "test" && item.check.test.is_some())
                && item.state == "failing"
                && let Some(origin) = &item.culprit
            {
                sources
                    .entry(origin.as_str())
                    .or_default()
                    .insert(item.check.clone());
            }
        }
        sources
    }

    pub fn tests_caused_by(&self, commit: &str) -> BTreeSet<Check> {
        self.failures
            .iter()
            .flat_map(|block| &block.items)
            .filter(|item| {
                matches!(item.kind.as_str(), "test" | "block")
                    && item.state == "failing"
                    && item.culprit.as_deref() == Some(commit)
            })
            .map(|item| item.check.clone())
            .collect()
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Good,
    Bad,
    Unknown,
}

#[derive(Deserialize, Serialize)]
struct Judge {
    complete: bool,
    reproduced: BTreeSet<String>,
    verdicts: BTreeMap<String, Verdict>,
    new: Vec<Value>,
}

pub enum Judgment {
    Accepted,
    NotReproduced(Vec<String>),
    Rejected(Value),
}

fn judge(
    git: &Git,
    commit: &str,
    seen: &str,
    base: &str,
    block: &str,
    checks: &[&Check],
) -> Result<Judge> {
    let keys: Vec<_> = checks.iter().map(|check| &check.key).collect();
    let tests: Vec<_> = checks
        .iter()
        .filter_map(|check| check.test.as_ref())
        .collect();
    let data = serde_json::to_vec(&json!({
        "version": 1, "commit": commit, "seen":seen, "base":base, "block":block, "keys":keys, "tests":tests,
    }))?;
    let command = ["test", "judge", "--json"];
    let out = aigit::run(&git.common_dir, &command, Some(&data))
        .ok_or_else(|| Error::new("aigit", "没能运行 aigit test judge"))?;
    let answer = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    Ok(serde_json::from_value(checked(
        answer,
        "aigit test judge",
        &out.stderr,
    )?)?)
}

fn by_block(checks: &[Check]) -> BTreeMap<&str, Vec<&Check>> {
    let mut blocks = BTreeMap::<_, Vec<_>>::new();
    for check in checks {
        blocks.entry(check.block.as_str()).or_default().push(check);
    }
    blocks
}

pub struct Probes<'a> {
    pub git: &'a Git,
    pub leases: Option<&'a Store>,
}

impl Probes<'_> {
    fn judge(
        &self,
        commit: &str,
        seen: &str,
        base: &str,
        block: &str,
        checks: &[&Check],
    ) -> Result<Judge> {
        let run = || judge(self.git, commit, seen, base, block, checks);
        match self.leases {
            Some(store) => crate::work::while_judging(self.git, store, run),
            None => run(),
        }
    }

    pub fn evaluate(
        &self,
        candidate: &str,
        seen: &str,
        base: &str,
        checks: &[Check],
    ) -> Result<Judgment> {
        let mut missing = Vec::new();
        for (block, group) in by_block(checks) {
            let result = self.judge(candidate, seen, base, block, &group)?;
            let rejected = || Judgment::Rejected(json!({"block":block, "judge":result}));
            if !result.complete || !result.new.is_empty() {
                return Ok(rejected());
            }
            for check in group {
                let key = &check.key;
                match (result.reproduced.contains(key), result.verdicts.get(key)) {
                    (true, Some(Verdict::Good)) => {}
                    (false, Some(Verdict::Good | Verdict::Unknown)) => missing.push(key.clone()),
                    _ => return Ok(rejected()),
                }
            }
        }
        Ok(if missing.is_empty() {
            Judgment::Accepted
        } else {
            Judgment::NotReproduced(missing)
        })
    }

    pub fn needs_hold(
        &self,
        candidate: &str,
        seen: &str,
        base: &str,
        checks: &[Check],
    ) -> Result<bool> {
        for (block, group) in by_block(checks) {
            let result = self.judge(candidate, seen, base, block, &group)?;
            if !result.complete {
                return aigit_plugin_kit::err(
                    "judge_incomplete",
                    format!("{block} 没能核对工作目录版本"),
                );
            }
            if !result.new.is_empty() || result.verdicts.values().any(|v| *v == Verdict::Bad) {
                return Ok(true);
            }
            if !result
                .reproduced
                .iter()
                .all(|key| result.verdicts.get(key) == Some(&Verdict::Good))
            {
                return aigit_plugin_kit::err(
                    "judge_unknown",
                    format!("{block} 无法确定该版本能否使用停下后的主干"),
                );
            }
        }
        Ok(false)
    }
}
