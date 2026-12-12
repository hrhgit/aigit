//! Deserialization types for Lean `QueueV3` golden traces (`formal/queue-v3-golden.jsonl`).
use serde::Deserialize;
use serde_json::Value;
use std::fs;

const GOLDEN_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../formal/queue-v3-golden.jsonl"
);

#[derive(Debug, Deserialize)]
pub struct Scenario {
    pub seed: u64,
    pub name: String,
    pub required: Vec<String>,
    pub file: Option<String>,
    pub empty_change: Option<usize>,
    pub merge_rules: Vec<MergeRule>,
    pub steps: Vec<Value>,
    pub obs: Vec<Obs>,
}

#[derive(Debug, Deserialize)]
pub struct MergeRule {
    pub main: Option<String>,
    pub kind: String,
    pub change: Option<usize>,
    pub version: Option<usize>,
    pub outcome: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct CheckObs {
    pub by: String,
    pub decision: Option<String>,
    pub about: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ActiveObs {
    pub entry: i64,
    pub kind: String,
    pub change: Option<usize>,
    pub version: Option<usize>,
    pub reverts: Option<String>,
    pub to: Option<String>,
    pub upto: Option<String>,
    pub state: String,
    pub candidate: Option<String>,
    pub main: Option<String>,
    pub rebuilt: bool,
    pub checks: Vec<CheckObs>,
}

#[derive(Debug, Deserialize)]
pub struct EndedObs {
    pub entry: i64,
    pub kind: String,
    pub change: Option<usize>,
    pub version: Option<usize>,
    pub reverts: Option<String>,
    pub to: Option<String>,
    pub upto: Option<String>,
    pub state: String,
    pub candidate: Option<String>,
    pub main: Option<String>,
    pub landed_commit: Option<String>,
    pub reason: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct LandingObs {
    pub commit: String,
    pub change: usize,
    pub version: usize,
    pub reverted: bool,
}

#[derive(Debug, Deserialize)]
pub struct Obs {
    pub main: String,
    pub ref_main: String,
    pub required: Vec<String>,
    pub closed: Vec<usize>,
    pub queue: Vec<ActiveObs>,
    pub ended: Vec<EndedObs>,
    pub landings: Vec<LandingObs>,
    pub reverted: Vec<String>,
    pub step_note: String,
    pub used: Option<bool>,
    #[serde(flatten)]
    pub rules: Option<RuleObs>,
}

#[derive(Debug, Deserialize)]
pub struct RuleObs {
    pub union: bool,
    pub attempts: Vec<i64>,
    pub built: Vec<Build>,
}

#[derive(Debug, Deserialize)]
pub struct Build {
    pub commit: String,
    pub f: Vec<usize>,
}

pub fn load_scenarios() -> Vec<Scenario> {
    let text =
        fs::read_to_string(GOLDEN_PATH).unwrap_or_else(|e| panic!("read {GOLDEN_PATH}: {e}"));
    let out: Vec<Scenario> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, l)| serde_json::from_str(l).unwrap_or_else(|e| panic!("line {}: {e}", i + 1)))
        .collect();
    assert!(!out.is_empty(), "{GOLDEN_PATH} is empty");
    for sc in &out {
        if let Some(file) = &sc.file {
            assert_eq!(file, "f", "{}: unknown file fixture", sc.name);
            assert!(sc.merge_rules.is_empty(), "{}: mixed fixtures", sc.name);
        }
        for obs in &sc.obs {
            assert_eq!(
                sc.file.is_some(),
                obs.rules.is_some(),
                "{}: missing or unexpected rule observations",
                sc.name
            );
        }
    }
    out
}
