//! aigit-multi 的事实提供方接口。
use crate::{delivery, sessions, store};
use aigit_plugin_kit::{Result, err, git::Git};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Deserialize)]
struct Request {
    protocol: u32,
    op: String,
    #[serde(default)]
    machine: String,
    #[serde(default)]
    sources: BTreeMap<String, String>,
}

pub fn receive(start: &Path, request: Value) -> Result<Value> {
    let request: Request = serde_json::from_value(request)?;
    if request.protocol != 1 {
        return err("protocol", "aigit-message 需要 multi-facts v1");
    }
    let git = Git::discover(start, false)?;
    let result = match request.op.as_str() {
        "receive" => {
            let sources: Vec<_> = request.sources.into_iter().collect();
            let state = store::merge_sources(&git, &sources)?;
            let deliveries = delivery::automatic(&git, start, &state, &request.machine)?;
            json!({"merged_sources":sources.len(),"deliveries":deliveries})
        }
        "refresh" if !request.machine.is_empty() => {
            let errors = sessions::refresh(&git, start, &request.machine)?;
            let deliveries =
                delivery::automatic(&git, start, &store::read(&git)?, &request.machine)?;
            json!({"history_errors":errors,"deliveries":deliveries})
        }
        _ => {
            return err(
                "protocol",
                "aigit-message 需要 receive 或带机器号的 refresh",
            );
        }
    };
    Ok(json!({"ok":true,"protocol":1,"op":request.op,"result":result}))
}
