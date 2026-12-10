//! CLI-side view adapters translating the kernel's unified `changes` / `close`
//! JSON shape back into the stable CLI `--json` output of `status`, `show`,
//! `ls`, `dirs --status`, and `close`.
use aigit_core::error::{Error, Result};
use serde_json::{Value, json};

/// Convert a failed `changes[*]` item (`ok: false`) back into a kernel `Error`.
pub(super) fn item_err(item: &Value) -> Error {
    let code = match item["error"].as_str() {
        Some("not_found") => "not_found",
        Some("invalid") => "invalid",
        Some("usage") => "usage",
        _ => "error",
    };
    let msg = item["message"].as_str().unwrap_or("查询改动失败");
    let mut err = Error::new(code, msg);
    if !item["data"].is_null() {
        err = err.with(item["data"].clone());
    }
    err
}

fn change_obj(item: &Value) -> Value {
    json!({
        "id": item["id"],
        "title": item["title"],
        "name": item["name"],
        "state": item["state"],
        "created": item["created"],
        "closed": item["closed"],
        "close_reason": item["close_reason"],
        "who": item["who"],
        "opened_seq": item["opened_seq"],
    })
}

fn cli_last_landed(item: &Value) -> Value {
    match item["last_landing"].as_object() {
        Some(ll) => json!({
            "version": ll.get("version").cloned().unwrap_or(Value::Null),
            "head": ll.get("head").cloned().unwrap_or(Value::Null),
            "main": ll.get("main_commit").cloned().unwrap_or(Value::Null),
        }),
        None => Value::Null,
    }
}

fn cli_landed(item: &Value) -> Value {
    let list: Vec<Value> = item["landings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            json!({
                "version": l["version"],
                "main": l["main_commit"],
                "reverted": l["reverted"],
                "who": l["who"],
                "head": l["head"],
            })
        })
        .collect();
    json!(list)
}

/// Adapt one kernel `op: "queue"` entry into the stable CLI `--json` shape,
/// keeping backward-compatible `main_at`, `updated`, and `waiting` `detail`
/// fields derived from the kernel's `main` and `checks`.
pub fn cli_entry(raw: &Value) -> Value {
    let Some(obj) = raw.as_object() else {
        return raw.clone();
    };
    let mut out = obj.clone();
    out.insert(
        "main_at".into(),
        obj.get("main").cloned().unwrap_or(Value::Null),
    );
    let updated = obj
        .get("ended")
        .and_then(Value::as_i64)
        .or_else(|| {
            obj.get("checks")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().filter_map(|c| c["time"].as_i64()).max())
        })
        .or_else(|| obj.get("enqueued").and_then(Value::as_i64))
        .unwrap_or(0);
    out.insert("updated".into(), json!(updated));
    if obj.get("state").and_then(Value::as_str) == Some("waiting")
        && let Some(pending) = obj
            .get("checks")
            .and_then(Value::as_array)
            .and_then(|arr| arr.iter().find(|c| c["decision"] == "pending"))
    {
        out.insert("reason".into(), json!("hook"));
        let mut detail = json!({"message": pending["message"].as_str().unwrap_or("")});
        if let Some(by) = pending["by"]
            .as_str()
            .filter(|b| !b.is_empty() && *b != crate::plugin::pre_land::POINT)
        {
            detail["by"] = json!(by);
        }
        if pending["paths"].is_array() {
            detail["paths"] = pending["paths"].clone();
        }
        if pending["auto"] == true {
            detail["auto"] = json!(true);
        }
        out.insert("detail".into(), detail);
    }
    Value::Object(out)
}

/// Adapt an `op: "queue"` response (`{"entries": [...]}`) into the CLI shape.
pub fn cli_queue(raw: &Value) -> Value {
    let entries: Vec<Value> = raw["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(cli_entry)
        .collect();
    json!({"entries": entries})
}

/// Adapt one unified kernel change object (with `conflicts`, `landings`, `queue`)
/// into the CLI `status` / `close` JSON object, taking `machine` and
/// `merge_rules` from the center handle (`op: "main"`).
pub(super) fn cli_status(item: &Value, main: &Value, machine: &str, merge_rules: &str) -> Value {
    json!({
        "change": change_obj(item),
        "version": item["latest"],
        "versions": item["version_count"],
        "main": main,
        "machine": machine,
        "merge_rules": merge_rules,
        "behind": item["behind"],
        "conflicts": item["conflicts"],
        "queue": cli_entry(&item["queue"]),
        "last_entry_state": item["last_entry_state"],
        "landed": cli_landed(item),
        "last_landed": cli_last_landed(item),
    })
}

/// Adapt a single-id `op: "changes"` response (with all 5 `with` sections)
/// into the CLI `aigit show --json` shape.
pub fn cli_show(resp: &Value, machine: &str, merge_rules: &str) -> Result<Value> {
    let item = resp["changes"]
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| Error::new("not_found", "没有找到这个改动"))?;
    if item["ok"] != true {
        return Err(item_err(item));
    }
    let mut out = cli_status(item, &resp["main"], machine, merge_rules);
    out["all_versions"] = item["versions"].clone();
    out["dir"] = item["dir"].clone();
    Ok(out)
}

/// Adapt an `op: "changes"` response (`open: true` or `all: true`) into the
/// CLI `aigit ls --json` shape.
pub fn cli_ls(resp: &Value) -> Value {
    let found: Vec<Value> = resp["changes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            json!({
                "id": item["id"],
                "title": item["title"],
                "name": item["name"],
                "who": item["who"],
                "state": item["state"],
                "created": item["created"],
                "versions": item["version_count"],
                "landed": item["landing_count"],
                "conflicts": item["conflict_count"],
                "last_entry_state": item["last_entry_state"],
            })
        })
        .collect();
    json!({"changes": found})
}

/// Adapt one unified kernel change item (with `conflicts` and `queue`) into
/// the CLI `aigit dirs --status --json` per-directory `status` object.
pub(super) fn cli_dir_status(item: &Value, main: &Value) -> Value {
    json!({
        "change": change_obj(item),
        "version": item["latest"],
        "versions": item["version_count"],
        "main": main,
        "behind": item["behind"],
        "conflicts": item["conflicts"],
        "queue": cli_entry(&item["queue"]),
        "last_landed": cli_last_landed(item),
    })
}
