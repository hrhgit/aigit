//! aigit-multi 的事实提供方接口。
use crate::store;
use aigit_plugin_kit::{Result, err, git::Git};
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
        return err("protocol", "aigit-message 需要 multi-facts v1 receive");
    }
    let git = Git::discover(start, false)?;
    let sources: Vec<_> = request.sources.into_iter().collect();
    let merged = store::merge_sources(&git, &sources)?;
    Ok(json!({"ok":true,"protocol":1,"op":"receive","result":{"merged_sources":merged}}))
}
