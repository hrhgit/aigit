//! aigit-bigfile：大文件和热点文件。给规范、提醒 agent、列热点、出拆分任务。
//!
//! 和 aigit 只经命令、事件和 `--json` 来往，不依赖内核的代码。

pub mod aigit;
pub mod config;
pub mod events;
pub mod files;
pub mod git;
pub mod glob;
pub mod hot;
pub mod outline;
pub mod remind;
pub mod rules;
pub mod state;
pub mod status;
pub mod task;

use serde_json::{Value, json};
use std::fmt;

/// 出错时给人和程序看的东西。
#[derive(Debug)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({"ok": false, "error": self.code, "message": self.message, "data": null})
    }
}

pub fn err<T>(code: &'static str, message: impl Into<String>) -> Result<T> {
    Err(Error::new(code, message))
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new("io", e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::new("json", e.to_string())
    }
}

/// 当前的 Unix 时间（秒）。
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}
