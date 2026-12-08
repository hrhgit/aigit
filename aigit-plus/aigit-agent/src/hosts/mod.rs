//! Host-specific adapters are separated by host. Shared host helpers live here:
//! reading the fields of a payload, one set of rules for every host.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod dsh;
mod lineage;

use crate::contract::{Host, Moment, Reply, Subagent};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

type Obj = Map<String, Value>;

/// The payload as a JSON object.
fn object(payload: &Value) -> Result<&Obj, String> {
    payload
        .as_object()
        .ok_or_else(|| "payload must be a JSON object".to_string())
}

/// A field that may be missing or `null`; when present, `get` must read it
/// or the payload is refused, saying it must be `what`.
fn opt<'a, T>(
    obj: &'a Obj,
    key: &str,
    what: &str,
    get: impl Fn(&'a Value) -> Option<T>,
) -> Result<Option<T>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => get(v)
            .map(Some)
            .ok_or_else(|| format!("{key} must be {what}")),
    }
}

/// A string field; empty counts as missing.
fn opt_str(obj: &Obj, key: &str) -> Result<Option<String>, String> {
    let s = opt(obj, key, "a string", Value::as_str)?;
    Ok(s.filter(|s| !s.is_empty()).map(str::to_string))
}

fn opt_bool(obj: &Obj, key: &str) -> Result<Option<bool>, String> {
    opt(obj, key, "a boolean", Value::as_bool)
}

fn opt_u64(obj: &Obj, key: &str) -> Result<Option<u64>, String> {
    opt(obj, key, "a non-negative integer", Value::as_u64)
}

/// The tool's name (`tool_name`): a string that is not blank.
fn tool_name(obj: &Obj) -> Result<&str, String> {
    let name = opt(obj, "tool_name", "a string", Value::as_str)?;
    let name = name.filter(|n| !n.trim().is_empty());
    name.ok_or_else(|| "missing tool_name".into())
}

/// The first of `keys` that holds a boolean.
fn any_bool(obj: &Obj, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_bool))
}

/// Whether any of `keys` in `obj` carries a non-zero / non-empty partial-read
/// parameter (`offset`, `limit`, `pages`, `StartLine`, `EndLine`, `ByteOffset`,
/// `view_range`, etc.) so partial reads are excluded from `Tool::reads` (S-12).
pub(super) fn has_range_arg(obj: &Obj, keys: &[&str]) -> bool {
    keys.iter().any(|k| {
        obj.get(*k).is_some_and(|v| match v {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::String(s) => !s.trim().is_empty(),
            Value::Array(a) => !a.is_empty(),
            Value::Object(m) => !m.is_empty(),
        })
    })
}

/// A hook name as the payload carries it: trimmed, never empty.
fn hook_field<'a>(field: Option<&'a Value>, key: &str) -> Result<Option<&'a str>, String> {
    match field {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Err(format!("{key} must not be empty")),
        Some(Value::String(s)) => Ok(Some(s.trim())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

/// The hook's name from the payload's `key`, else from the command line.
fn payload_first<'a>(obj: &'a Obj, key: &str, hook: Option<&'a str>) -> Result<&'a str, String> {
    match hook_field(obj.get(key), key)? {
        Some(name) => Ok(name),
        None => hook
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| format!("missing {key}")),
    }
}

/// The hook's name from the command line, else from the payload; when both
/// are given they must be the `same` hook.
fn command_first<'a>(
    hook: Option<&'a str>,
    body: Option<&'a str>,
    same: impl Fn(&str, &str) -> bool,
) -> Result<&'a str, String> {
    let cli = match hook.map(str::trim) {
        Some("") => return Err("hook argument must not be empty".into()),
        cli => cli,
    };
    match (cli, body) {
        (Some(c), Some(b)) if !same(c, b) => Err(format!(
            "hook argument '{c}' does not match payload hook '{b}'"
        )),
        (Some(name), _) | (None, Some(name)) => Ok(name),
        (None, None) => Err("missing hook name in payload and no hook argument given".into()),
    }
}

/// The child agent behind a call, for hosts that name it `agent_id` (and
/// `agent_type`) and end it with `SubagentStop`; `str` reads a string field.
fn agent_field(
    obj: &Obj,
    end: bool,
    str: fn(&Obj, &str) -> Result<Option<String>, String>,
    lineage: impl FnOnce(&mut Subagent),
) -> Result<Option<Subagent>, String> {
    let Some(id) = str(obj, "agent_id")? else {
        return match end {
            true => Err("SubagentStop requires agent_id".into()),
            false => Ok(None),
        };
    };
    let mut actor = lineage::actor(id, str(obj, "agent_type")?, end);
    lineage(&mut actor);
    Ok(Some(actor))
}

/// Claude Code's and Codex's answer: context for the hook of the moment,
/// or a request to go on at the end of a turn.
fn hook_output(moment: Moment, reply: &Reply, failure: bool) -> Option<Value> {
    let text = match reply {
        Reply::Nothing => return None,
        Reply::Continue { reason } => return Some(json!({"decision": "block", "reason": reason})),
        Reply::Context { text } => text,
    };
    let name = match moment {
        Moment::SessionStart => "SessionStart",
        Moment::TurnStart => "UserPromptSubmit",
        Moment::BeforeTool => "PreToolUse",
        Moment::AfterTool if failure => "PostToolUseFailure",
        Moment::AfterTool => "PostToolUse",
        _ => return None,
    };
    Some(json!({"hookSpecificOutput": {"hookEventName": name, "additionalContext": text}}))
}

/// A command's exit code, at the top of a tool's response or in its
/// `metadata`.
fn exit_code(response: &Obj) -> Option<i64> {
    let top = response.get("exit_code").and_then(Value::as_i64);
    top.or_else(|| response.get("metadata")?.get("exit_code")?.as_i64())
}

/// Parse file headers from the patch format used by Codex and dsh.
/// `Some([])` means a recognized empty patch. `None` means the input did not
/// contain a patch marker or a file header.
fn parse_apply_patch_paths(patch: &str) -> Option<Vec<PathBuf>> {
    const PATH_HEADERS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    let mut paths = Vec::new();
    for raw_line in patch.lines() {
        // Patch content lines start with `+`, `-`, or a space. Keep leading
        // whitespace significant so content cannot be mistaken for a header.
        let line = raw_line.trim_end_matches('\r').trim_end();
        if let Some(path) = PATH_HEADERS.iter().find_map(|h| line.strip_prefix(h))
            && !path.is_empty()
        {
            let path = PathBuf::from(path);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    let mut lines = patch.trim().lines().map(str::trim);
    let empty = lines.next() == Some("*** Begin Patch")
        && lines.next() == Some("*** End Patch")
        && lines.next().is_none();
    (!paths.is_empty() || empty).then_some(paths)
}

/// Whether `value` carries a non-empty error or failure indicator.
fn has_non_empty_value(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::Number(_) => true,
    }
}

/// Whether a host's stop reason string indicates an error, limit, or interruption.
fn is_failed_stop_reason(reason: &str) -> bool {
    let r = reason.trim().to_ascii_lowercase();
    matches!(
        r.as_str(),
        "aborted"
            | "error"
            | "blocked"
            | "max-tokens"
            | "max_tokens"
            | "interrupted"
            | "forked"
            | "refusal"
            | "rate_limit"
            | "rate-limit"
            | "quota"
            | "quota_exceeded"
            | "model_context_window_exceeded"
    )
}

/// Whether `name` is one of the whitespace-separated names in `list`.
fn listed(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|n| n == name)
}

pub fn all() -> Vec<Box<dyn Host>> {
    vec![
        Box::new(claude::Claude),
        Box::new(codex::Codex),
        Box::new(agy::Agy),
        Box::new(dsh::Dsh),
    ]
}

pub fn by_name(name: &str) -> Option<Box<dyn Host>> {
    match name {
        "claude" => Some(Box::new(claude::Claude)),
        "codex" => Some(Box::new(codex::Codex)),
        "agy" => Some(Box::new(agy::Agy)),
        "dsh" => Some(Box::new(dsh::Dsh)),
        _ => None,
    }
}
