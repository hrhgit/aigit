//! The test plugin compares and repeats a specific failed check for a caller.
//! A reply describes observations only. It is not a landing verdict.
use super::{Diagnostic, build::System};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub base: String,
    pub version: String,
    pub definition: String,
    pub block: Option<String>,
    pub command_hash: String,
    pub system: System,
    pub diagnostics: Vec<Diagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<Test>,
}

/// JUnit identity. `file` is only an argument for the configured rerun.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Test {
    pub class: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestOrigin {
    pub test: Test,
    pub commit: String,
    pub dir: Option<String>,
    /// Main passed this test. Releasing it requires a passing candidate retry.
    pub fixed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub commit: String,
    pub dir: Option<String>,
    pub source: String,
    pub all_errors: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retry {
    pub version: String,
    pub main: String,
    pub state: String,
    pub exit_code: Option<i32>,
    pub log: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub origin: Option<Origin>,
    pub retry: Option<Retry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tests: Vec<TestOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
}
