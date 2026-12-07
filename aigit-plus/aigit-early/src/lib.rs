//! aigit-early：提前发现不碰同一个文件的冲突（名字暂定）。
//!
//! 只经 `aigit` / `git` 命令和 JSON 和 aigit 来往。设计见 `docs/plus/early-conflict.md`。

pub mod aigit;
pub mod check;
pub mod diff;
pub mod git;
pub mod names;
pub mod report;
pub mod state;
pub mod unique;

use serde_json::{Value, json};
use std::fmt;

/// 出错时给命令行和 JSON 用的错误。
#[derive(Debug)]
pub struct EarlyError {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, EarlyError>;

impl EarlyError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"ok": false, "error": self.code, "message": self.message})
    }
}

pub fn err<T>(code: &'static str, message: impl Into<String>) -> Result<T> {
    Err(EarlyError::new(code, message))
}

impl fmt::Display for EarlyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EarlyError {}

impl From<std::io::Error> for EarlyError {
    fn from(e: std::io::Error) -> Self {
        Self::new("io", e.to_string())
    }
}

impl From<serde_json::Error> for EarlyError {
    fn from(e: serde_json::Error) -> Self {
        Self::new("json", e.to_string())
    }
}

/// 现在的 Unix 秒数。
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 提交号、改动号截短给人看。
pub fn short_id(id: &str) -> &str {
    &id[..8.min(id.len())]
}
