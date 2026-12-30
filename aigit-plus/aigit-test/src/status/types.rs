//! JSON output types for `aigit test status --json`.

use crate::item::Item;
use crate::state::{FailureRow, RunningInfo};
use aigit_diagnostics_kit::review::Test;
use aigit_plugin_kit::aigit::RegistrationReport;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize)]
pub struct UntestedInfo {
    pub count: usize,
    pub commits: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CulpritInfo {
    pub commit: String,
    pub change: Option<String>,
    pub dir: Option<String>,
    pub external: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureItemInfo {
    pub key: String,
    pub block: String,
    pub kind: String,
    pub name: String,
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<Test>,
    pub state: String,
    pub culprit: Option<String>,
    pub dir: Option<String>,
    pub candidates: Vec<String>,
    pub since_commit: String,
    pub source: String,
}

impl FailureItemInfo {
    pub(crate) fn from_row(row: &FailureRow, block_display_name: &str) -> Self {
        Self {
            key: row.item_key.clone(),
            block: row.block_key.clone(),
            kind: row.item.kind_str().to_string(),
            name: row.item.display_name(block_display_name),
            path: row.item.path().map(str::to_string),
            test: match &row.item {
                Item::Test { class, name, file } => Some(Test {
                    class: class.clone(),
                    name: name.clone(),
                    file: file.clone(),
                }),
                _ => None,
            },
            state: row.state.clone(),
            culprit: row.culprit_commit.clone(),
            dir: row.culprit_dir.clone(),
            candidates: row.candidates.clone(),
            since_commit: row.since_commit.clone(),
            source: row.source.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FailureInfo {
    pub block: String,
    pub state: String,
    pub since_commit: Option<String>,
    pub last_good_commit: Option<String>,
    pub culprit: Option<CulpritInfo>,
    pub subsequent_failures: u32,
    pub timed_out: bool,
    pub output_tail: String,
    pub updated_at: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_tests: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<FailureItemInfo>,
    /// Not confirmed on the last tested main (its recheck timed out, or a
    /// suite-only round left it alone): the next `part` round checks it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeldInfo {
    pub dir: Option<String>,
    pub key: String,
    pub todo: bool,
    pub paths: Vec<String>,
    pub text: String,
    pub reason: String,
    pub since: i64,
    pub block: String,
    pub commit: Option<String>,
    pub change: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    pub dir: String,
    pub main: String,
    pub key: String,
    pub block: String,
    pub culprit_commit: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AlarmInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    pub kind: String,
    pub text: String,
    pub since: i64,
    pub block: String,
    pub subsequent_failures: u32,
    pub culprit_commit: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gone_tests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped_tests: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added_tests: Vec<String>,
    /// `uncovered`: the files, each with where it was found
    /// (`read`, `graph` or `read+graph`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<UncoveredFile>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UncoveredFile {
    pub path: String,
    pub source: String,
    pub since: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<crate::fast::Snapshot>,
    pub ok: bool,
    pub configured: bool,
    pub installed: bool,
    pub registration: RegistrationReport,
    pub mode: String,
    pub main: Option<String>,
    pub last_tested: Option<String>,
    pub last_passed: Option<String>,
    pub running: Option<RunningInfo>,
    pub untested: UntestedInfo,
    /// Background rounds pause until this Unix second (`aigit-test.restHours`).
    pub rest_until: Option<i64>,
    pub failures: Vec<FailureInfo>,
    pub held: Vec<HeldInfo>,
    pub alarms: Vec<AlarmInfo>,
    pub notifications: Vec<Notification>,
    pub notice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shared: Option<crate::shared::SharedStatus>,
}
