//! aigit-test: post-landing trunk testing plugin for aigit.
//!
//! Communicates with aigit strictly via `aigit` / `git` commands and JSON.

pub mod bisect;
pub mod config;
pub mod engine;
pub mod git;
pub mod glob;
pub mod hash;
pub mod notify;
pub mod platform;
pub mod runner;
pub mod state;
pub mod status;
pub mod worker;

use serde_json::{Value, json};
use std::fmt;

/// Structured error for CLI and internal reporting.
#[derive(Debug)]
pub struct TestError {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, TestError>;

impl TestError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "ok": false,
            "error": self.code,
            "message": self.message,
        })
    }
}

pub fn err<T>(code: &'static str, message: impl Into<String>) -> Result<T> {
    Err(TestError::new(code, message))
}

impl fmt::Display for TestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TestError {}

impl From<std::io::Error> for TestError {
    fn from(e: std::io::Error) -> Self {
        Self::new("io", e.to_string())
    }
}

impl From<rusqlite::Error> for TestError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new("db", e.to_string())
    }
}

impl From<serde_json::Error> for TestError {
    fn from(e: serde_json::Error) -> Self {
        Self::new("json", e.to_string())
    }
}
