//! Summarize the CLI's local record observations.
use aigit_plugin_kit::aigit;
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn collect(start: &Path) -> Option<Value> {
    let mut cmd = aigit::command(start);
    cmd.args(["status", "--json", "--record-only"])
        .env("AIGIT_NO_RUNNER", "1");
    let out = aigit::output(&mut cmd, None)?;
    let status: Value = serde_json::from_slice(&out.stdout).ok()?;
    let current = status.get("record")?;
    let others = status["record_dirs"].as_array()?;
    let mut gap = 0;
    let mut unknown = 0;
    for record in std::iter::once(current).chain(others) {
        match record["state"].as_str() {
            Some("gap") => gap += 1,
            Some("unknown") => unknown += 1,
            _ => {}
        }
    }
    Some(json!({"gap": gap, "unknown": unknown}))
}
