//! Queue user operations that do not belong in the background runner loop:
//! `aigit queue retry` and on-read `queue_alarms` for `aigit status`.
use crate::center::Center;
use crate::plugin::pre_land;
use crate::queue_text::queue_alarm_line;
use crate::workdir::cli_entry;
use aigit_core::error::Result;
use aigit_core::platform::now;
use serde_json::{Value, json};

/// Default `aigit.queueAlarm` seconds (30 minutes; 0 disables alarms).
const DEFAULT_ALARM_SECS: u64 = 1800;

/// `aigit queue retry <id>`: withdraw ONLY `pending` verdicts on entry `id`,
/// targeting the exact object (`about`: candidate or version) each pending
/// verdict was recorded on; `pass` and `fail` verdicts are untouched.
/// If the entry is not `waiting` or has no `pending` verdicts, does nothing and
/// sets `retried: false`.
pub(crate) fn retry_entry(center: &Center, id: i64) -> Result<Value> {
    let raw = center.ask(json!({"op": "queue", "entry": id}))?;
    let entry = raw["entries"][0].clone();
    if entry["state"].as_str() != Some("waiting") {
        let mut out = cli_entry(&entry);
        out["retried"] = json!(false);
        return Ok(out);
    }
    let cand = entry["candidate"].as_str().filter(|s| !s.is_empty());
    let ver = (entry["kind"].as_str() == Some("land"))
        .then(|| entry["version"].as_str().filter(|s| !s.is_empty()))
        .flatten();
    let targets: Vec<(String, String)> = entry["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["decision"] == "pending")
        .filter_map(|c| {
            let by = c["by"].as_str().filter(|s| !s.is_empty())?;
            let commit = match c["about"].as_str() {
                Some("version") => ver,
                Some("candidate") => cand,
                _ => c["commit"].as_str().filter(|s| !s.is_empty()),
            }?;
            Some((by.to_string(), commit.to_string()))
        })
        .collect();
    if targets.is_empty() {
        let mut out = cli_entry(&entry);
        out["retried"] = json!(false);
        return Ok(out);
    }
    for (by, commit) in targets {
        center
            .ask(json!({"op": "verdict", "by": by, "commit": commit, "decision": Value::Null}))?;
    }
    let after = center.ask(json!({"op": "queue", "entry": id}))?;
    let mut out = cli_entry(&after["entries"][0]);
    out["retried"] = json!(true);
    Ok(out)
}

/// Compute on-read `queue_alarms` for `aigit status`: active entries waiting
/// longer than `aigit.queueAlarm` seconds (0 disables) plus `hook_infra` alarms.
/// Skips querying `op: "queue"` when `known_wanted == Some(0)` (just observed in
/// the same read-only `status` call).
pub(crate) fn alarms(center: &Center, known_wanted: Option<i64>) -> Result<Vec<Value>> {
    let alarm_after = center
        .git
        .config_secs("aigit.queueAlarm", DEFAULT_ALARM_SECS)
        .as_secs() as i64;
    let mut out = Vec::new();
    if alarm_after > 0 && known_wanted != Some(0) {
        let q = center.ask(json!({"op": "queue", "all": false}))?;
        let entries = q["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let ts = now();
        for (idx, entry) in entries.iter().enumerate() {
            let enqueued = entry["enqueued"].as_i64().unwrap_or(ts);
            let waited = ts - enqueued;
            if waited < alarm_after {
                continue;
            }
            let pending = entry["checks"]
                .as_array()
                .and_then(|arr| arr.iter().find(|c| c["decision"] == "pending"));
            let (by, message) = match pending {
                Some(p) => {
                    let by = p["by"]
                        .as_str()
                        .filter(|b| !b.is_empty())
                        .map(|b| json!(b))
                        .unwrap_or(Value::Null);
                    let msg = p["message"].as_str().unwrap_or("").to_string();
                    (by, msg)
                }
                None => (Value::Null, String::new()),
            };
            out.push(json!({
                "entry": entry["entry"],
                "kind": entry["kind"],
                "change": entry["change"],
                "version": entry["version"],
                "state": entry["state"],
                "enqueued": enqueued,
                "waited": waited.max(0),
                "ahead": idx as i64,
                "by": by,
                "message": message,
            }));
        }
    }
    out.extend(pre_land::infra_alarms(center)?);
    Ok(out)
}

/// Checks that are broken right now, for `aigit queue ls`, with a ready line of text.
pub(crate) fn broken_checks(center: &Center) -> Result<Vec<Value>> {
    let mut alarms = pre_land::infra_alarms(center)?;
    for alarm in &mut alarms {
        alarm["text"] = json!(queue_alarm_line(alarm).trim());
    }
    Ok(alarms)
}
