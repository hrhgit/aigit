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
}
