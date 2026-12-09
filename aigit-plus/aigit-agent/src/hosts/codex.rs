//! Codex CLI host adapter (verified against `codex-cli 0.173.0`).

mod wake;

use super::{Obj, any_bool, exit_code, listed, object};
use crate::contract::{
    HookEvent, Host, Moment, Reply, Tool, ToolHoldSpec, TurnEnd, TurnOutcome, WakeCall,
};
use serde_json::Value;
use std::path::PathBuf;

pub struct Codex;

const SHELL_TOOLS: &str = "Bash bash shell shell_command exec_command local_shell";

const CLAUDE_COMPAT_EDIT_TOOLS: &str = "Edit Write MultiEdit NotebookEdit";

const READ_ONLY_TOOLS: &str = "read_file list_dir grep_files find_files view_image web_search
    update_plan request_user_input Read Grep Glob LS WebFetch WebSearch";

impl Host for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String> {
        parse_payload(self.name(), hook, payload, true)
    }

    fn parse_owned(&self, hook: Option<&str>, payload: Value) -> Result<Option<HookEvent>, String> {
        let mut ev = match parse_payload(self.name(), hook, &payload, false)? {
            Some(ev) => ev,
            None => return Ok(None),
        };
        ev.raw = payload;
        Ok(Some(ev))
    }

    fn resolve_lineage(&self, event: &HookEvent) -> Option<(Option<String>, bool)> {
        let mut actor = event.subagent.clone()?;
        let end = event.hook_name == "SubagentStop";
        super::lineage::codex(&mut actor, &event.raw, end)?;
        Some((actor.parent, actor.parent_is_root))
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        HOLD_SPEC
    }

    /// Codex `hooks.json` omits `PreModelRequest` to avoid per-model subprocesses,
    /// so denied foreground holds are reclaimed on subsequent tool progress (M-06).
    fn emits_before_model(&self) -> bool {
        false
    }

    fn context_at(&self) -> &'static [Moment] {
        &[
            Moment::SessionStart,
            Moment::TurnStart,
            Moment::AfterTool,
            Moment::BeforeTool,
        ]
    }

    /// Empty words print nothing.
    fn body(&self, event: &HookEvent, reply: &Reply) -> Option<Value> {
        match reply {
            Reply::Context { text: t } | Reply::Continue { reason: t } if t.is_empty() => None,
            _ => super::hook_output(event.moment, reply, false),
        }
    }

    fn can_wake(&self) -> bool {
        true
    }

    /// `codex queue` never cuts into a running turn: Codex holds the words
    /// until the turn is over.
    fn wake_checks_idle(&self) -> bool {
        true
    }

    fn wake_address(&self, event: &HookEvent) -> Option<String> {
        wake::wake_address(event)
    }

    fn wake(&self, call: &WakeCall) -> Result<(), String> {
        wake::wake(call)
    }
}

/// Single-source `BeforeTool` hold table maintained right beside [`parse_tool`] (L-12).
const HOLD_SPEC: ToolHoldSpec = ToolHoldSpec {
    foreground_tools: &[
        "Bash",
        "bash",
        "shell",
        "shell_command",
        "exec_command",
        "local_shell",
        "apply_patch",
        "MultiEdit",
    ],
    background_tools: &[],
    background_prefixes: &[],
    background_bool_keys: &["run_in_background", "background"],
};

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
    eager: bool,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let event_name = super::payload_first(obj, "hook_event_name", hook)?;
    let moment = match event_name {
        "SessionStart" => Moment::SessionStart,
        "SessionEnd" => Moment::SessionEnd,
        "UserPromptSubmit" => Moment::TurnStart,
        "PreModelRequest" => Moment::BeforeModel,
        "PreToolUse" => Moment::BeforeTool,
        "PostToolUse" => Moment::AfterTool,
        "SubagentStop" | "Stop" | "Interrupt" => Moment::TurnEnd,
        _ => return Ok(None),
    };
    let end = event_name == "SubagentStop";
    let subagent = super::agent_field(obj, end, opt_trimmed, |actor| {
        if eager {
            super::lineage::codex(actor, payload, end);
        }
    })?;
    let tool = matches!(moment, Moment::BeforeTool | Moment::AfterTool);
    Ok(Some(HookEvent {
        host: host_name.to_string(),
        moment,
        hook_name: event_name.into(),
        session: opt_trimmed(obj, "session_id")?,
        subagent,
        cwd: opt_trimmed(obj, "cwd")?.map(PathBuf::from),
        tool: tool.then(|| parse_tool(moment, obj)).transpose()?,
        turn_end: (moment == Moment::TurnEnd)
            .then(|| parse_turn_end(obj, event_name))
            .transpose()?,
        raw: if eager { payload.clone() } else { Value::Null },
    }))
}

/// A string field, trimmed; blank counts as missing.
fn opt_trimmed(obj: &Obj, key: &str) -> Result<Option<String>, String> {
    let s = super::opt(obj, key, "a string", Value::as_str)?;
    Ok(s.and_then(text))
}

/// Trimmed text, when there is any.
fn text(s: &str) -> Option<String> {
    Some(s.trim()).filter(|s| !s.is_empty()).map(str::to_string)
}

fn parse_tool(moment: Moment, obj: &Obj) -> Result<Tool, String> {
    let name = super::tool_name(obj)?.trim().to_string();
    let input = match obj.get("tool_input") {
        None | Some(Value::Null) => None,
        Some(v @ (Value::Object(_) | Value::String(_))) => Some(v),
        Some(_) => return Err("tool_input must be a JSON object or string".to_string()),
    };
    let (writes, command) = if listed(SHELL_TOOLS, &name) {
        (None, shell_command(input))
    } else if name == "apply_patch" {
        (apply_patch_paths(input), None)
    } else if listed(CLAUDE_COMPAT_EDIT_TOOLS, &name) {
        let paths = edit_tool_paths(&name, input);
        ((!paths.is_empty()).then_some(paths), None)
    } else if listed(READ_ONLY_TOOLS, &name) {
        (Some(Vec::new()), None)
    } else {
        (None, None)
    };
    let reads = read_paths(&name, input);
    let looks = look_paths(&name, input);
    let (ok, background) = if moment == Moment::AfterTool {
        let raw_ok = parse_tool_ok(obj);
        if raw_ok == Some(false) {
            // A failed background tool launch did not leave work running (M-05).
            (Some(false), false)
        } else {
            let bg = is_background_tool(moment, input, obj.get("tool_response"));
            ((!bg).then_some(raw_ok).flatten(), bg)
        }
    } else {
        (
            None,
            is_background_tool(moment, input, obj.get("tool_response")),
        )
    };
    Ok(Tool {
        name,
        id: opt_trimmed(obj, "tool_use_id")?,
        writes,
        reads,
        looks,
        command,
        ok,
        background,
    })
}

/// The file a reading tool reads whole. Only tools whose purpose is reading
/// one file count; listing, searching, and partial-range reads do not (S-12).
fn read_paths(name: &str, input: Option<&Value>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if matches!(name, "read_file" | "Read")
        && let Some(obj) = input.and_then(Value::as_object)
        && !super::has_range_arg(
            obj,
            &[
                "offset",
                "limit",
                "pages",
                "start_line",
                "end_line",
                "view_range",
                "indentation",
            ],
        )
        && obj.get("mode").and_then(Value::as_str) != Some("indentation")
        && let Some(s) = ["file_path", "path"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_str))
    {
        push_path(&mut paths, s);
    }
    paths
}

/// The file or directory a reading, listing or searching tool looks in:
/// `read_file` (`file_path`), `list_dir` (`dir_path`), `grep_files` and
/// `find_files` (`path`), and the Claude-compatible names.
fn look_paths(name: &str, input: Option<&Value>) -> Vec<PathBuf> {
    let keys: &[&str] = match name {
        "read_file" | "Read" => &["file_path", "path"],
        "list_dir" => &["dir_path", "path"],
        "grep_files" | "find_files" | "Grep" | "Glob" | "LS" => &["path", "dir_path"],
        _ => return Vec::new(),
    };
    let mut paths = Vec::new();
    if let Some(obj) = input.and_then(Value::as_object)
        && let Some(s) = keys
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_str))
    {
        push_path(&mut paths, s);
    }
    paths
}

fn shell_command(input: Option<&Value>) -> Option<String> {
    let input = input?;
    if let Some(s) = input.as_str() {
        return text(s);
    }
    let obj = input.as_object()?;
    let from_command = match obj.get("command") {
        Some(Value::String(s)) => text(s),
        Some(Value::Array(arr)) => {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            let script = match parts[..] {
                [
                    "bash" | "sh" | "zsh" | "/bin/bash" | "/bin/sh",
                    "-c" | "-lc",
                    script,
                ] => text(script),
                _ => None,
            };
            let whole = parts.len() == arr.len() && !parts.is_empty();
            whole
                .then(|| script.or_else(|| text(&parts.join(" "))))
                .flatten()
        }
        _ => None,
    };
    from_command.or_else(|| obj.get("cmd").and_then(Value::as_str).and_then(text))
}

fn apply_patch_paths(input: Option<&Value>) -> Option<Vec<PathBuf>> {
    let input = input?;
    let patch_text = input.as_str().or_else(|| {
        let obj = input.as_object()?;
        ["input", "patch", "command"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_str))
    });
    super::parse_apply_patch_paths(patch_text?)
}

fn edit_tool_paths(name: &str, input: Option<&Value>) -> Vec<PathBuf> {
    let Some(obj) = input.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    if let Some(s) = ["file_path", "notebook_path", "path"]
        .iter()
        .filter_map(|key| obj.get(*key).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
    {
        push_path(&mut paths, s);
    }
    if name == "MultiEdit"
        && let Some(edits) = obj.get("edits").and_then(Value::as_array)
    {
        for edit in edits {
            let path = ["file_path", "path"]
                .iter()
                .find_map(|key| edit.get(*key).and_then(Value::as_str));
            if let Some(s) = path {
                push_path(&mut paths, s);
            }
        }
    }
    paths
}

/// Push a path once, trimmed; blank ones are left out.
fn push_path(paths: &mut Vec<PathBuf>, raw: &str) {
    if let Some(path) = text(raw).map(PathBuf::from)
        && !paths.contains(&path)
    {
        paths.push(path);
    }
}

fn parse_tool_ok(obj: &Obj) -> Option<bool> {
    let response = obj.get("tool_response").and_then(Value::as_object);
    if let Some(response) = response {
        if response.get("interrupted").and_then(Value::as_bool) == Some(true) {
            return Some(false);
        }
        if let Some(code) = exit_code(response) {
            return Some(code == 0);
        }
    }
    if let Some(ok) = obj.get("success").and_then(Value::as_bool) {
        return Some(ok);
    }
    if let Some(is_err) = obj.get("is_error").and_then(Value::as_bool) {
        return Some(!is_err);
    }
    let response = response?;
    if let Some(is_err) = any_bool(response, &["is_error", "isError"]) {
        return Some(!is_err);
    }
    if let Some(ok) = any_bool(response, &["success", "ok"]) {
        return Some(ok);
    }
    match response.get("status").and_then(Value::as_str) {
        Some("completed" | "success" | "ok") => Some(true),
        Some("failed" | "error" | "denied" | "cancelled" | "canceled") => Some(false),
        _ => None,
    }
}

fn is_background_tool(moment: Moment, input: Option<&Value>, response: Option<&Value>) -> bool {
    let yes = |obj: &Obj, key: &str| obj.get(key).and_then(Value::as_bool) == Some(true);
    if let Some(obj) = input.and_then(Value::as_object)
        && (yes(obj, "run_in_background") || yes(obj, "background"))
    {
        return true;
    }
    if moment != Moment::AfterTool {
        return false;
    }
    let Some(resp) = response.and_then(Value::as_object) else {
        return false;
    };
    let task = ["backgroundTaskId", "background_task_id"]
        .iter()
        .find_map(|key| resp.get(*key).and_then(Value::as_str));
    if yes(resp, "background") || yes(resp, "running") || task.is_some_and(|s| text(s).is_some()) {
        return true;
    }
    let present = |v: Option<&Value>| v.is_some_and(|v| !v.is_null());
    let has_exit_code = present(resp.get("exit_code"))
        || present(resp.get("metadata").and_then(|m| m.get("exit_code")));
    !has_exit_code && present(resp.get("process_id"))
}

fn parse_turn_end(obj: &Obj, event_name: &str) -> Result<TurnEnd, String> {
    let continued = super::opt_bool(obj, "stop_hook_active")?.unwrap_or(false);
    // Whether one of the space-separated `keys` holds the boolean `value`.
    let any = |keys: &str, value: bool| {
        let mut keys = keys.split_whitespace();
        keys.any(|key| obj.get(key).and_then(Value::as_bool) == Some(value))
    };
    let error = obj.get("error").is_some_and(super::has_non_empty_value);
    let failed = event_name == "Interrupt"
        || any("interrupted aborted is_error", true)
        || error
        || any("success", false)
        || obj
            .get("stop_reason")
            .or_else(|| obj.get("reason"))
            .and_then(Value::as_str)
            .is_some_and(super::is_failed_stop_reason);
    let tasks = obj.get("background_tasks").and_then(Value::as_array);
    let mut counts = ["active_jobs", "active_subagents"].iter();
    let active = any("fully_idle fullyIdle", false)
        || any(
            "has_background_tasks has_background_work background running",
            true,
        )
        || tasks.is_some_and(|tasks| !tasks.is_empty())
        || counts.any(|key| obj.get(*key).and_then(Value::as_u64).is_some_and(|n| n > 0));
    let idle = any("fully_idle fullyIdle", true)
        || any("has_background_tasks has_background_work", false)
        || tasks.is_some_and(Vec::is_empty);
    let background = if active {
        Some(true)
    } else if idle {
        Some(false)
    } else {
        None
    };
    // Codex's standard Stop payload has no activity inventory. A prior tool
    // event can still provide background evidence to the core via Tool.
    let outcome = if failed {
        TurnOutcome::Failed
    } else if event_name == "Stop" {
        TurnOutcome::Normal
    } else {
        TurnOutcome::Unknown
    };
    Ok(TurnEnd {
        outcome,
        background,
        can_continue: matches!(event_name, "Stop" | "SubagentStop"),
        continued,
    })
}
