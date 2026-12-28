//! What a host accepts as `--model` and `--effort`, read from the host itself.

use crate::launch::LaunchError;
use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Model {
    pub model: String,
    /// Empty when the host does not say which efforts this model takes.
    #[serde(default)]
    pub efforts: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ModelList {
    /// `false` when the host also takes models it does not list.
    pub complete: bool,
    pub models: Vec<Model>,
}

/// Run a native listing command and return its standard output.
pub fn ask(program: &str, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, LaunchError> {
    let mut command = Command::new(program);
    command.args(args);
    let out = aigit_plugin_kit::aigit::output_result(&mut command, input)
        .map_err(|error| LaunchError::new("models_failed", error.message))?;
    if out.code != 0 {
        let detail = format!("{program} 退出码 {}：{}", out.code, out.stderr.trim());
        return Err(LaunchError::new("models_failed", detail));
    }
    Ok(out.stdout)
}

pub fn unreadable(host: &str) -> LaunchError {
    LaunchError::new("models_failed", format!("读不懂 {host} 给出的模型列表"))
}
