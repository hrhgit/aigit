use aigit_plugin_kit::center::{Client, checked};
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
    pub runner: String,
    pub state: String,
}

impl Facts {
    pub fn read(client: &Client) -> Result<Self> {
        Ok(serde_json::from_value(client.json(&["test", "status"])?)?)
    }

    pub fn compile_origins(&self) -> BTreeMap<&str, BTreeSet<Check>> {
        let mut sources = BTreeMap::<_, BTreeSet<_>>::new();
        for item in self.failures.iter().flat_map(|block| &block.items) {
            if item.kind == "compile"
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
    verdicts: BTreeMap<String, Verdict>,
    new: Vec<Value>,
}

fn judge(git: &Git, commit: &str, block: &str, keys: &[&str]) -> Result<Judge> {
    let data = serde_json::to_vec(&json!({
        "version": 1, "commit": commit, "block":block, "keys":keys,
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

fn by_block(checks: &[Check]) -> BTreeMap<&str, Vec<&str>> {
    let mut blocks = BTreeMap::<_, Vec<_>>::new();
    for check in checks {
        blocks
            .entry(check.block.as_str())
            .or_default()
            .push(check.key.as_str());
    }
    blocks
}

pub struct Probes<'a> {
    pub git: &'a Git,
    pub leases: Option<&'a Store>,
}

impl Probes<'_> {
    fn judge(&self, commit: &str, block: &str, keys: &[&str]) -> Result<Judge> {
        let run = || judge(self.git, commit, block, keys);
        match self.leases {
            Some(store) => crate::work::while_judging(store, run),
            None => run(),
        }
    }

    pub fn still_broken(&self, main: &str, checks: &[Check]) -> Result<bool> {
        for (block, keys) in by_block(checks) {
            let result = self.judge(main, block, &keys)?;
            if !result.complete
                || !keys
                    .iter()
                    .all(|key| result.verdicts.get(*key) == Some(&Verdict::Bad))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn rejects(&self, candidate: &str, checks: &[Check]) -> Result<Option<Value>> {
        for (block, keys) in by_block(checks) {
            let result = self.judge(candidate, block, &keys)?;
            if !result.complete
                || !result.new.is_empty()
                || !keys
                    .iter()
                    .all(|key| result.verdicts.get(*key) == Some(&Verdict::Good))
            {
                return Ok(Some(json!({"block":block, "judge":result})));
            }
        }
        Ok(None)
    }

    pub fn needs_hold(&self, candidate: &str, checks: &[Check]) -> Result<bool> {
        for (block, keys) in by_block(checks) {
            let result = self.judge(candidate, block, &keys)?;
            if !result.complete {
                return aigit_plugin_kit::err(
                    "judge_incomplete",
                    format!("{block} 没能编译核对工作目录版本"),
                );
            }
            if !result.new.is_empty() || result.verdicts.values().any(|v| *v == Verdict::Bad) {
                return Ok(true);
            }
            if !keys
                .iter()
                .all(|key| result.verdicts.get(*key) == Some(&Verdict::Good))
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
