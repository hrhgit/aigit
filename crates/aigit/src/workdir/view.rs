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

fn legacy_last_landed(item: &Value) -> Value {
    match item["last_landing"].as_object() {
        Some(ll) => json!({
            "version": ll.get("version").cloned().unwrap_or(Value::Null),
            "head": ll.get("head").cloned().unwrap_or(Value::Null),
            "main": ll.get("main_commit").cloned().unwrap_or(Value::Null),
        }),
        None => Value::Null,
    }
}

fn legacy_landed(item: &Value) -> Value {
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

/// Adapt one unified kernel change object (with `conflicts`, `landings`, `queue`)
/// into the legacy CLI `status` / `close` JSON object, taking `machine` and
/// `merge_rules` from an `op: "main"` response `meta`.
pub(super) fn legacy_status(item: &Value, main: &Value, meta: &Value) -> Value {
    json!({
        "change": change_obj(item),
        "version": item["latest"],
        "versions": item["version_count"],
        "main": main,
        "machine": meta["machine"],
        "merge_rules": meta["merge_rules"],
        "behind": item["behind"],
        "conflicts": item["conflicts"],
        "queue": item["queue"],
        "last_entry_state": item["last_entry_state"],
        "landed": legacy_landed(item),
        "last_landed": legacy_last_landed(item),
    })
}

/// Adapt a single-id `op: "changes"` response (with all 5 `with` sections)
/// into the legacy CLI `aigit show --json` shape.
pub fn legacy_show(resp: &Value, meta: &Value) -> Result<Value> {
    let item = resp["changes"]
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| Error::new("not_found", "没有找到这个改动"))?;
    if item["ok"] != true {
        return Err(item_err(item));
    }
    let mut out = legacy_status(item, &resp["main"], meta);
    out["all_versions"] = item["versions"].clone();
    out["dir"] = item["dir"].clone();
    Ok(out)
}

/// Adapt an `op: "changes"` response (`open: true` or `all: true`) into the
/// legacy CLI `aigit ls --json` shape.
pub fn legacy_ls(resp: &Value) -> Value {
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
/// the legacy CLI `aigit dirs --status --json` per-directory `status` object.
pub(super) fn legacy_dir_status(item: &Value, main: &Value) -> Value {
    json!({
        "change": change_obj(item),
        "version": item["latest"],
        "versions": item["version_count"],
        "main": main,
        "behind": item["behind"],
        "conflicts": item["conflicts"],
        "queue": item["queue"],
        "last_landed": legacy_last_landed(item),
    })
}
