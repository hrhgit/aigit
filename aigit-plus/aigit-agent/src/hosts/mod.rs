//! List the bundle and collect native matcher snippets from its sibling adapters.

use crate::contract::CONTRACT_VERSION;
use crate::extension;
use aigit_host_kit::Bundled;
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Deserialize)]
struct Metadata {
    version: u32,
    id: String,
    matchers: Map<String, Value>,
    text: String,
}

fn metadata() -> Result<Vec<Metadata>, String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut entries = Vec::new();
    for host in Bundled::ALL {
        let entry: Metadata = extension::query(&host.program()?, "metadata", &cwd)?;
        if entry.version != CONTRACT_VERSION || entry.id != host.as_str() {
            return Err(format!("{} 宿主元数据的版本或名称不匹配", host.as_str()));
        }
        entries.push(entry);
    }
    Ok(entries)
}

pub fn names() -> Vec<&'static str> {
    Bundled::ALL.into_iter().map(Bundled::as_str).collect()
}

pub fn emit_matchers_json() -> Result<Value, String> {
    let matchers: Map<_, _> = metadata()?
        .into_iter()
        .map(|entry| (entry.id, Value::Object(entry.matchers)))
        .collect();
    Ok(json!({"ok": true, "matchers": matchers}))
}

pub fn emit_matchers_text() -> Result<String, String> {
    let sections: Vec<_> = metadata()?
        .into_iter()
        .map(|entry| entry.text)
        .filter(|text| !text.is_empty())
        .collect();
    Ok(sections.join("\n\n"))
}
