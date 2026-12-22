//! aigit-multi 的事实提供方接口。
use crate::store;
use aigit_plugin_kit::{Error, Result, git::Git, err};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
struct Request {
    protocol: u32,
    op: String,
    sources: BTreeMap<String, String>,
}

pub fn receive(start: &Path, request: Value) -> Result<Value> {
    let request: Request = serde_json::from_value(request)?;
    if request.protocol != 1 || request.op != "receive" {
        return err("protocol", "aigit-max 需要 multi-facts v1 receive");
    }
    let git = Git::discover(start, false)?;
    let sources: Vec<_> = request.sources.into_iter().collect();
    let merged = store::merge_sources(&git, &sources)?;
    Ok(json!({"ok":true,"protocol":1,"op":"receive","result":{"merged_sources":merged}}))
}

pub fn main_request(git: &Git) -> Result<(String, String)> {
    let output = aigit_plugin_kit::aigit::json(
        &git.common_dir,
        &["request", "--json"],
    )
    .ok_or_else(|| Error::new("aigit", "无法取得本机机器号"))?;
    if !output.0 || output.1["machine"].as_str().is_none() {
        return err("aigit", "aigit request 未返回本机机器号");
    }
    Ok((
        output.1["machine"].as_str().unwrap().into(),
        output.1["main"].as_str().unwrap_or_default().into(),
    ))
}
