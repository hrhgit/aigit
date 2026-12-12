//! Host-specific adapters are separated by host. Shared host helpers live here:
//! reading the fields of a payload, one set of rules for every host.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod dsh;
mod lineage;
mod util;

use crate::contract::{
    Host, HostWakeAdapter, Moment, Reply, Subagent, TurnEnd, TurnOutcome, WakeAdapter,
};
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

/// Trimmed non-empty string (`None` when empty or whitespace-only).
pub(super) fn trim_non_empty(s: &str) -> Option<String> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// A string field, trimmed; empty or whitespace-only counts as missing.
fn opt_str(obj: &Obj, key: &str) -> Result<Option<String>, String> {
    let s = opt(obj, key, "a string", Value::as_str)?;
    Ok(s.and_then(trim_non_empty))
}

/// Single empty-reply rule for all four hosts: whitespace-only `Context`,
/// `Deny`, or `Continue` becomes `Reply::Nothing` so no host emits empty JSON text.
pub fn non_empty_reply(reply: &Reply) -> &Reply {
    match reply {
        Reply::Context { text } if text.trim().is_empty() => &Reply::Nothing,
        Reply::Deny { reason } if reason.trim().is_empty() => &Reply::Nothing,
        Reply::Continue { reason } if reason.trim().is_empty() => &Reply::Nothing,
        other => other,
    }
}

/// Raw turn-end facts supplied by one host adapter.
pub(super) struct RawTurnEnd {
    pub failed: bool,
    pub normal: bool,
    pub background: Option<bool>,
    pub can_continue: bool,
    pub continued: bool,
}

/// Single turn-end rule for all four hosts.
pub(super) fn build_turn_end(raw: RawTurnEnd) -> TurnEnd {
    let outcome = if raw.failed {
        TurnOutcome::Failed
    } else if raw.normal {
        TurnOutcome::Normal
    } else {
        TurnOutcome::Unknown
    };
    TurnEnd {
        outcome,
        background: raw.background,
        can_continue: raw.can_continue,
        continued: raw.continued,
    }
}

/// Single subagent-end rule for all four hosts: a subagent's `TurnEnd` (whether
/// normal, failed, or unknown) ends the subagent and hands over its todos unless
/// the host reports active background work (`Some(true)`).
pub(super) fn is_subagent_end(moment: &Moment, turn_end: Option<&TurnEnd>) -> bool {
    *moment == Moment::TurnEnd && turn_end.is_none_or(|t| t.background != Some(true))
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

fn positive_usize(obj: &Obj, keys: &[&str]) -> Option<usize> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_u64))
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| n >= 1)
}

/// Extract a concrete 1-based inclusive `(start, end)` line range from tool
/// arguments (`view_range: [s, e]`, `StartLine`/`EndLine`, `start_line`/
/// `end_line`, or `offset`/`limit`). Returns `None` when the upper bound is
/// unknown or invalid.
pub(super) fn range_from_args(obj: &Obj) -> Option<(usize, usize)> {
    if let Some(arr) = obj.get("view_range").and_then(Value::as_array)
        && arr.len() == 2
        && let (Some(s), Some(e)) = (arr[0].as_u64(), arr[1].as_u64())
        && let (Ok(s), Ok(e)) = (usize::try_from(s), usize::try_from(e))
        && s >= 1
        && e >= s
    {
        return Some((s, e));
    }
    if let (Some(s), Some(e)) = (
        positive_usize(obj, &["StartLine", "start_line"]),
        positive_usize(obj, &["EndLine", "end_line"]),
    ) && e >= s
    {
        return Some((s, e));
    }
    if let Some(limit) = positive_usize(obj, &["limit"]) {
        let start = positive_usize(obj, &["offset"]).unwrap_or(1);
        let end = start.saturating_add(limit - 1);
        return Some((start, end));
    }
    None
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

/// Prefix used when CLI and payload hook names disagree (triggers CLI usage exit).
pub const USAGE_ERR_PREFIX: &str = "usage: ";

/// Single hook-name rule for all 4 hosts:
/// - if both CLI `hook` and payload `body` are present and disagree (`!same(cli, body)`),
///   return a `usage:` error;
/// - if only one is given, use it;
/// - if neither is given (or CLI arg is empty), return an error.
pub fn resolve_hook_name<'a>(
    hook: Option<&'a str>,
    body: Option<&'a str>,
    same: impl Fn(&str, &str) -> bool,
) -> Result<&'a str, String> {
    let cli = match hook.map(str::trim) {
        Some("") => return Err(format!("{USAGE_ERR_PREFIX}hook argument must not be empty")),
        cli => cli,
    };
    match (cli, body) {
        (Some(c), Some(b)) if !same(c, b) => Err(format!(
            "{USAGE_ERR_PREFIX}hook argument '{c}' does not match payload hook '{b}'"
        )),
        (Some(name), _) | (None, Some(name)) => Ok(name),
        (None, None) => Err("missing hook name in payload and no hook argument given".into()),
    }
}

/// The child agent behind a call, for hosts that name it `agent_id` (and
/// `agent_type`) and end it with `SubagentStop`.
fn agent_field(obj: &Obj, require_id: bool, end: bool) -> Result<Option<Subagent>, String> {
    let Some(id) = opt_str(obj, "agent_id")? else {
        return match require_id {
            true => Err("SubagentStop requires agent_id".into()),
            false => Ok(None),
        };
    };
    Ok(Some(lineage::actor(id, opt_str(obj, "agent_type")?, end)))
}

/// Claude Code's and Codex's answer: context for the hook of the moment,
/// or a request to go on at the end of a turn.
fn hook_output(moment: &Moment, reply: &Reply, failure: bool) -> Option<Value> {
    let text = match non_empty_reply(reply) {
        Reply::Nothing => return None,
        Reply::Deny { reason } => {
            return Some(json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            }));
        }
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

/// Extract only `*** Add File:` target paths from an `apply_patch` payload:
/// both Codex and dsh silently overwrite existing files on `Add File`, whereas
/// `Update File` is hunk-based and fails on context mismatch.
fn parse_apply_patch_add_paths(patch: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for raw_line in patch.lines() {
        let line = raw_line.trim_end_matches('\r').trim_end();
        if let Some(path) = line.strip_prefix("*** Add File: ")
            && !path.is_empty()
        {
            let path = PathBuf::from(path);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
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

/// Resolve a built-in host's reverse-wake adapter by name.
pub fn wake_adapter(name: &str) -> Option<Box<dyn WakeAdapter>> {
    by_name(name).map(|host| Box::new(HostWakeAdapter(host)) as Box<dyn WakeAdapter>)
}

/// Derived host-bundle `BeforeTool` matchers emitted from each host's single
/// Rust [`crate::contract::ToolHoldSpec`].
pub struct EmittedMatchers {
    pub agy_hooks_matcher: String,
    pub dsh_foreground_ts: String,
    pub dsh_background_ts: String,
    pub dsh_background_bool_keys_ts: String,
    pub dsh_whole_file_write_ts: String,
}

fn ts_string_array(items: &[&str]) -> String {
    let inner: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
    format!("[{}]", inner.join(", "))
}

fn ts_string_set(const_name: &str, items: &[&str]) -> String {
    if items.is_empty() {
        format!("const {const_name} = new Set<string>([])")
    } else {
        format!("const {const_name} = new Set({})", ts_string_array(items))
    }
}

pub fn emit_matchers() -> EmittedMatchers {
    let agy_spec = agy::Agy.before_tool_spec();
    let mut agy_tools: Vec<&str> = Vec::new();
    for &t in agy_spec
        .foreground_tools
        .iter()
        .chain(agy_spec.background_tools.iter())
        .chain(agy_spec.whole_file_write_tools.iter())
    {
        if !agy_tools.contains(&t) {
            agy_tools.push(t);
        }
    }
    let dsh_spec = dsh::Dsh.before_tool_spec();
    EmittedMatchers {
        agy_hooks_matcher: agy_tools.join("|"),
        dsh_foreground_ts: ts_string_set("FOREGROUND_HOLD_TOOLS", dsh_spec.foreground_tools),
        dsh_background_ts: ts_string_set("BACKGROUND_HOLD_TOOLS", dsh_spec.background_tools),
        dsh_background_bool_keys_ts: format!(
            "const BACKGROUND_BOOL_KEYS = {} as const",
            ts_string_array(dsh_spec.background_bool_keys)
        ),
        dsh_whole_file_write_ts: ts_string_set(
            "WHOLE_FILE_WRITE_TOOLS",
            dsh_spec.whole_file_write_tools,
        ),
    }
}

pub fn emit_matchers_json() -> Value {
    let emitted = emit_matchers();
    let agy_spec = agy::Agy.before_tool_spec();
    let dsh_spec = dsh::Dsh.before_tool_spec();
    json!({
        "ok": true,
        "matchers": {
            "agy": {
                "hooks_json_matcher": emitted.agy_hooks_matcher,
                "foreground_tools": agy_spec.foreground_tools,
                "background_tools": agy_spec.background_tools,
                "background_bool_keys": agy_spec.background_bool_keys,
                "whole_file_write_tools": agy_spec.whole_file_write_tools,
            },
            "dsh": {
                "foreground_hold_tools_ts": emitted.dsh_foreground_ts,
                "background_hold_tools_ts": emitted.dsh_background_ts,
                "background_bool_keys_ts": emitted.dsh_background_bool_keys_ts,
                "whole_file_write_tools_ts": emitted.dsh_whole_file_write_ts,
                "foreground_tools": dsh_spec.foreground_tools,
                "background_tools": dsh_spec.background_tools,
                "background_bool_keys": dsh_spec.background_bool_keys,
                "whole_file_write_tools": dsh_spec.whole_file_write_tools,
            },
        }
    })
}

pub fn emit_matchers_text() -> String {
    let emitted = emit_matchers();
    format!(
        "# hosts/agy/hooks.json (PreToolUse matcher)\n{}\n\n# hosts/dsh/src/index.ts\n{}\n{}\n{}\n{}",
        emitted.agy_hooks_matcher,
        emitted.dsh_foreground_ts,
        emitted.dsh_background_ts,
        emitted.dsh_background_bool_keys_ts,
        emitted.dsh_whole_file_write_ts,
    )
}
