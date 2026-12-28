//! Per-failure item identity and three-valued commit verdict (`Bad`, `Good`, `Unknown`).
//!
//! Attribution, boundary confirmation, stored failure state, and agent todo
//! reconciliation all operate at the granularity of an [`Item`]:
//! - [`Item::Compile`]: a single Cargo compiler error identified without line/column numbers;
//! - [`Item::Test`]: a single JUnit test case (`class`, `name`, optional `file`);
//! - [`Item::Block`]: fallback when neither compiler diagnostics nor JUnit failures exist.

use crate::hash::{push_field, sha256_hex};
use crate::junit::{CaseStatus, TestCase, full_case_name};
use crate::runner::RunOutcome;
use aigit_plugin_kit::diagnostics::Diagnostic;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// One individual failure tracked independently through bisect, state, and delivery.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    /// One compiler error; `message` is the digest of the headline message without line/column numbers.
    Compile {
        target: String,
        path: String,
        code: String,
        message: String,
    },
    /// One JUnit test case.
    Test {
        class: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<String>,
    },
    /// Whole block treated as a single failure when no structured report or diagnostics exist.
    Block,
}

/// Three-valued evaluation of an [`Item`] on a single commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Bad,
    Good,
    Unknown,
}

impl Item {
    pub fn from_diagnostic(d: &Diagnostic) -> Self {
        Self::Compile {
            target: d.target.clone(),
            path: d.path.clone(),
            code: d.code.clone(),
            message: d.message_digest.clone(),
        }
    }

    pub fn from_test_case(c: &TestCase) -> Self {
        Self::Test {
            class: c.class().to_string(),
            name: c.raw_name().to_string(),
            file: c.file.clone(),
        }
    }

    /// Stable canonical key used to match the same failure across commits and rounds.
    /// For `Test`, `file` is excluded so path attribute normalization changes do not split identity.
    pub fn key(&self) -> String {
        let mut buf = Vec::new();
        match self {
            Self::Compile {
                target,
                path,
                code,
                message,
            } => {
                for field in ["compile", target, path, code, message] {
                    push_field(&mut buf, field);
                }
                format!("compile:{}", sha256_hex(&buf))
            }
            Self::Test { class, name, .. } => {
                for field in ["test", class, name] {
                    push_field(&mut buf, field);
                }
                format!("test:{}", sha256_hex(&buf))
            }
            Self::Block => "block".to_string(),
        }
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Compile { .. } => "compile",
            Self::Test { .. } => "test",
            Self::Block => "block",
        }
    }

    pub fn is_compile(&self) -> bool {
        matches!(self, Self::Compile { .. })
    }

    pub fn display_name(&self, block_name: &str) -> String {
        match self {
            Self::Compile { target, code, .. } => {
                if target.is_empty() {
                    code.clone()
                } else {
                    format!("{target}:{code}")
                }
            }
            Self::Test { class, name, .. } => full_case_name(class, name),
            Self::Block => block_name.to_string(),
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Compile { path, .. } => Some(path.as_str()),
            Self::Test { file, .. } => file.as_deref(),
            Self::Block => None,
        }
    }

    /// Judge this item against a single command execution outcome.
    /// Timeouts and `not_run` outcomes are always [`Verdict::Unknown`].
    pub fn judge(&self, outcome: &RunOutcome) -> Verdict {
        if outcome.timed_out || outcome.not_run {
            return Verdict::Unknown;
        }
        match self {
            Self::Compile {
                target,
                path,
                code,
                message,
            } => {
                let matched = outcome.diagnostics.iter().any(|d| {
                    d.target == *target
                        && d.path == *path
                        && d.code == *code
                        && d.message_digest == *message
                });
                if matched {
                    Verdict::Bad
                } else if outcome.passed || outcome.built_targets.iter().any(|t| t == target) {
                    Verdict::Good
                } else {
                    Verdict::Unknown
                }
            }
            Self::Test { class, name, .. } => {
                if let Some(cases) = outcome.test_cases.as_deref() {
                    if let Some(found) = cases
                        .iter()
                        .find(|c| c.class() == class.as_str() && c.raw_name() == name.as_str())
                    {
                        match found.status {
                            CaseStatus::Fail => Verdict::Bad,
                            CaseStatus::Pass | CaseStatus::Skip => Verdict::Good,
                        }
                    } else if outcome.passed {
                        Verdict::Good
                    } else {
                        Verdict::Unknown
                    }
                } else if outcome.passed && outcome.report_error.is_none() {
                    // Rerun command succeeded with no matching tests (test did not exist yet).
                    Verdict::Good
                } else {
                    Verdict::Unknown
                }
            }
            Self::Block => {
                if outcome.passed {
                    Verdict::Good
                } else {
                    Verdict::Bad
                }
            }
        }
    }
}

/// Extract the distinct failing items observed in `outcome`, ordered with
/// compile items first, then test items, falling back to a single `Item::Block`.
pub fn extract_items(outcome: &RunOutcome) -> Vec<Item> {
    if outcome.passed || outcome.not_run {
        return Vec::new();
    }
    if outcome.timed_out {
        return vec![Item::Block];
    }
    let mut items = Vec::new();
    for diag in &outcome.diagnostics {
        items.push(Item::from_diagnostic(diag));
    }
    if let Some(cases) = outcome.test_cases.as_deref() {
        for case in cases {
            if case.status == CaseStatus::Fail {
                items.push(Item::from_test_case(case));
            }
        }
    }
    if items.is_empty() {
        items.push(Item::Block);
        return items;
    }
    let mut seen = BTreeSet::new();
    items.retain(|item| seen.insert(item.key()));
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_plugin_kit::diagnostics::cargo_output;
    use serde_json::json;

    fn base_outcome() -> RunOutcome {
        RunOutcome {
            attempt: None,
            system: None,
            passed: false,
            diagnostics: Vec::new(),
            built_targets: Vec::new(),
            timed_out: false,
            not_run: false,
            output_tail: String::new(),
            test_cases: None,
            report_error: None,
            duration_ms: 0,
            cpu_user_ms: None,
            cpu_sys_ms: None,
        }
    }

    fn compile_diag(target: &str, path: &str, code: &str, line: u64, msg: &str) -> Diagnostic {
        let raw = format!(
            "{}\n{}",
            json!({
                "reason": "compiler-message",
                "target": {"name": target},
                "message": {
                    "level": "error",
                    "message": msg,
                    "code": {"code": code},
                    "spans": [{"is_primary": true, "file_name": path, "line_start": line, "column_start": 1}]
                }
            }),
            json!({"reason": "build-finished", "success": false})
        );
        cargo_output(raw.as_bytes()).diagnostics.unwrap().remove(0)
    }

    #[test]
    fn compile_verdict_covers_bad_good_built_target_unknown_and_line_moves() {
        let d_line10 = compile_diag("app", "src/main.rs", "E0308", 10, "mismatched types");
        let d_line25 = compile_diag("app", "src/main.rs", "E0308", 25, "mismatched types");
        let d_other = compile_diag("core", "src/lib.rs", "E0425", 3, "cannot find value");
        let item = Item::from_diagnostic(&d_line10);
        assert_eq!(item, Item::from_diagnostic(&d_line25));
        assert_eq!(item.key(), Item::from_diagnostic(&d_line25).key());

        // Present on moved line -> Bad
        let mut out_bad = base_outcome();
        out_bad.diagnostics = vec![d_line25];
        assert_eq!(item.judge(&out_bad), Verdict::Bad);

        // Overall build passed -> Good
        let mut out_pass = base_outcome();
        out_pass.passed = true;
        assert_eq!(item.judge(&out_pass), Verdict::Good);

        // Build failed on another target, but `app` built -> Good
        let mut out_built = base_outcome();
        out_built.diagnostics = vec![d_other.clone()];
        out_built.built_targets = vec!["app".to_string()];
        assert_eq!(item.judge(&out_built), Verdict::Good);

        // Build failed and `app` was NOT built -> Unknown
        let mut out_blocked = base_outcome();
        out_blocked.diagnostics = vec![d_other];
        assert_eq!(item.judge(&out_blocked), Verdict::Unknown);

        // Timeout or not_run -> always Unknown
        let mut out_to = base_outcome();
        out_to.timed_out = true;
        assert_eq!(item.judge(&out_to), Verdict::Unknown);
        let mut out_nr = base_outcome();
        out_nr.not_run = true;
        assert_eq!(item.judge(&out_nr), Verdict::Unknown);
    }

    #[test]
    fn test_verdict_covers_fail_pass_skip_absent_and_compile_failure() {
        let item = Item::Test {
            class: "aigit-test::all".to_string(),
            name: "math::add".to_string(),
            file: Some("tests/math.rs".to_string()),
        };

        let mut fail = base_outcome();
        fail.test_cases = Some(vec![TestCase::new(
            "aigit-test::all",
            "math::add",
            CaseStatus::Fail,
            None,
        )]);
        assert_eq!(item.judge(&fail), Verdict::Bad);

        // Other test failed, this one passed -> Good!
        let mut other_fail = base_outcome();
        other_fail.passed = false;
        other_fail.test_cases = Some(vec![
            TestCase::new("aigit-test::all", "math::add", CaseStatus::Pass, None),
            TestCase::new("aigit-test::all", "math::sub", CaseStatus::Fail, None),
        ]);
        assert_eq!(item.judge(&other_fail), Verdict::Good);

        // Skipped -> Good
        let mut skip = base_outcome();
        skip.passed = true;
        skip.test_cases = Some(vec![TestCase::new(
            "aigit-test::all",
            "math::add",
            CaseStatus::Skip,
            None,
        )]);
        assert_eq!(item.judge(&skip), Verdict::Good);

        // Command passed and test absent (did not exist yet) -> Good
        let mut absent_ok = base_outcome();
        absent_ok.passed = true;
        absent_ok.test_cases = Some(vec![]);
        assert_eq!(item.judge(&absent_ok), Verdict::Good);

        // Command failed and no report (e.g. compile failure) -> Unknown
        let no_report_fail = base_outcome();
        assert_eq!(item.judge(&no_report_fail), Verdict::Unknown);

        // Timeout / not_run -> Unknown
        let mut to = base_outcome();
        to.timed_out = true;
        assert_eq!(item.judge(&to), Verdict::Unknown);
    }

    #[test]
    fn block_verdict_covers_pass_fail_timeout_and_not_run() {
        let mut pass = base_outcome();
        pass.passed = true;
        assert_eq!(Item::Block.judge(&pass), Verdict::Good);

        let fail = base_outcome();
        assert_eq!(Item::Block.judge(&fail), Verdict::Bad);

        let mut to = base_outcome();
        to.timed_out = true;
        assert_eq!(Item::Block.judge(&to), Verdict::Unknown);

        let mut nr = base_outcome();
        nr.not_run = true;
        assert_eq!(Item::Block.judge(&nr), Verdict::Unknown);
    }
}
