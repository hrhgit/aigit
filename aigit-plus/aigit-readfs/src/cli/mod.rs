//! `aigit-readfs` 命令行子模块：按职责拆分为 `run`、`cow`、`connect`、`setup`、`setup_io`、`swap`、`follow`。

pub mod connect;
pub mod cow;
pub mod follow;
pub mod run;
pub mod setup;
pub mod setup_io;
pub mod swap;

use crate::fail;
use aigit_readfs::{Error, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) fn ok_or_fail(done: Result<Value>) -> i32 {
    match done {
        Ok(value) => {
            aigit_plugin_kit::out::line(value);
            0
        }
        Err(e) => fail(&e, None),
    }
}

pub(crate) fn canon(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map_err(|e| Error::new("io", format!("{}：{e}", path.display())))
}
