//! Codex CLI host adapter (verified against `codex-cli 0.173.0`).

use crate::contract::{HookEvent, Host, Moment, Output, Reply, Subagent, Tool, TurnEnd};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Codex;

const SHELL_TOOLS: &[&str] = &[
    "Bash",
    "bash",
    "shell",
    "shell_command",
    "exec_command",
    "local_shell",
];

const CLAUDE_COMPAT_EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit"];

const READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_files",
    "find_files",
    "view_image",
    "web_search",
    "update_plan",
    "request_user_input",
    "Read",
    "Grep",
    "Glob",
    "LS",
    "WebFetch",
    "WebSearch",
];

impl Host for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String> {
        let obj = payload
            .as_object()
            .ok_or_else(|| "payload must be a JSON object".to_string())?;

        let event_name = extract_event_name(obj, hook)?;
        let Some(moment) = map_moment(&event_name) else {
            return Ok(None);
        };

        let session = optional_non_empty_str(obj, "session_id")?;
        let cwd = optional_non_empty_str(obj, "cwd")?.map(PathBuf::from);
        let subagent_id = optional_non_empty_str(obj, "agent_id")?;
        let subagent = match subagent_id {
            Some(id) => Some(Subagent {
                id: Some(id),
                kind: optional_non_empty_str(obj, "agent_type")?,
            }),
            None => None,
        };

        let tool = match moment {
            Moment::BeforeTool | Moment::AfterTool => Some(parse_tool(moment, obj)?),
            _ => None,
        };
        let turn_end = match moment {
            Moment::TurnEnd => Some(parse_turn_end(obj, &event_name)?),
            _ => None,
        };

        Ok(Some(HookEvent {
            host: self.name().to_string(),
            moment,
            hook_name: event_name,
            session,
            subagent,
            cwd,
            tool,
            turn_end,
            raw: payload.clone(),
        }))
    }

    fn can_reply(&self, event: &HookEvent, reply: &Reply) -> bool {
        match (event.moment, reply) {
            (_, Reply::Nothing) => true,
            (
                Moment::SessionStart | Moment::TurnStart | Moment::AfterTool,
                Reply::Context { .. },
            ) => true,
            (Moment::BeforeTool, Reply::Deny { .. } | Reply::Context { .. }) => true,
            (Moment::TurnEnd, Reply::Continue { .. }) => event
                .turn_end
                .as_ref()
                .is_some_and(|turn_end| turn_end.can_continue),
            _ => false,
        }
    }

    fn render(&self, event: &HookEvent, reply: &Reply) -> Output {
        if !self.can_reply(event, reply) {
            return Output::quiet();
        }
        let body = match (event.moment, reply) {
            (Moment::SessionStart, Reply::Context { text }) if !text.is_empty() => json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": text,
                }
            }),
            (Moment::TurnStart, Reply::Context { text }) if !text.is_empty() => json!({
                "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit",
                    "additionalContext": text,
                }
            }),
            (Moment::BeforeTool, Reply::Deny { reason }) if !reason.is_empty() => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            }),
            (Moment::BeforeTool, Reply::Context { text }) if !text.is_empty() => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "additionalContext": text,
                }
            }),
            (Moment::AfterTool, Reply::Context { text }) if !text.is_empty() => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUse",
                    "additionalContext": text,
                }
            }),
            (Moment::TurnEnd, Reply::Continue { reason }) if !reason.is_empty() => json!({
                "decision": "block",
                "reason": reason,
            }),
            _ => return Output::quiet(),
        };

        Output {
            stdout: format!("{body}\n"),
            stderr: String::new(),
            code: 0,
        }
    }
}

fn extract_event_name(obj: &Map<String, Value>, hook: Option<&str>) -> Result<String, String> {
    if let Some(val) = obj.get("hook_event_name")
        && !val.is_null()
    {
        let name = val
            .as_str()
            .ok_or_else(|| "hook_event_name must be a string".to_string())?
            .trim();
        if name.is_empty() {
            return Err("hook_event_name must not be empty".to_string());
        }
        return Ok(name.to_string());
    }

    if let Some(name) = hook.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(name.to_string());
    }

    Err("missing hook_event_name".to_string())
}

fn map_moment(event_name: &str) -> Option<Moment> {
    match event_name {
        "SessionStart" => Some(Moment::SessionStart),
        "SessionEnd" => Some(Moment::SessionEnd),
        "UserPromptSubmit" => Some(Moment::TurnStart),
        "PreModelRequest" => Some(Moment::BeforeModel),
        "PreToolUse" => Some(Moment::BeforeTool),
        "PostToolUse" => Some(Moment::AfterTool),
        "Stop" | "Interrupt" => Some(Moment::TurnEnd),
        _ => None,
    }
}

fn optional_non_empty_str(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn parse_tool(moment: Moment, obj: &Map<String, Value>) -> Result<Tool, String> {
    let name = match obj.get("tool_name") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::String(_)) => return Err("tool_name must not be empty".to_string()),
        Some(_) => return Err("tool_name must be a string".to_string()),
        None => return Err("missing tool_name".to_string()),
    };

    let id = optional_non_empty_str(obj, "tool_use_id")?;

    let tool_input = match obj.get("tool_input") {
        None | Some(Value::Null) => None,
        Some(v @ (Value::Object(_) | Value::String(_))) => Some(v),
        Some(_) => return Err("tool_input must be a JSON object or string".to_string()),
    };

    let (writes, command) = classify_tool(&name, tool_input);
    let ok = match moment {
        Moment::AfterTool => parse_tool_ok(obj),
        _ => None,
    };
    let background = is_background_tool(moment, tool_input, obj.get("tool_response"));

    Ok(Tool {
        name,
        id,
        writes,
        command,
        ok,
        background,
    })
}

fn classify_tool(name: &str, tool_input: Option<&Value>) -> (Option<Vec<PathBuf>>, Option<String>) {
    if SHELL_TOOLS.contains(&name) {
        return (None, extract_shell_command(tool_input));
    }

    if name == "apply_patch" {
        let paths = extract_apply_patch_paths(tool_input);
        return (paths, None);
    }

    if CLAUDE_COMPAT_EDIT_TOOLS.contains(&name) {
        let paths = extract_edit_tool_paths(name, tool_input);
        return ((!paths.is_empty()).then_some(paths), None);
    }

    if READ_ONLY_TOOLS.contains(&name) {
        return (Some(Vec::new()), None);
    }

    (None, None)
}

fn extract_shell_command(tool_input: Option<&Value>) -> Option<String> {
    let input = tool_input?;
    if let Some(s) = input.as_str() {
        let trimmed = s.trim();
        return (!trimmed.is_empty()).then(|| trimmed.to_string());
    }
    let obj = input.as_object()?;
    if let Some(cmd_val) = obj.get("command") {
        if let Some(s) = cmd_val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        } else if let Some(arr) = cmd_val.as_array() {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if parts.len() == arr.len() && !parts.is_empty() {
                if parts.len() == 3
                    && matches!(parts[0], "bash" | "sh" | "zsh" | "/bin/bash" | "/bin/sh")
                    && matches!(parts[1], "-c" | "-lc")
                {
                    let trimmed = parts[2].trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
                let joined = parts.join(" ");
                let trimmed = joined.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    if let Some(s) = obj.get("cmd").and_then(Value::as_str) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn extract_apply_patch_paths(tool_input: Option<&Value>) -> Option<Vec<PathBuf>> {
    let input = tool_input?;
    let patch_text = input.as_str().or_else(|| {
        let obj = input.as_object()?;
        obj.get("input")
            .and_then(Value::as_str)
            .or_else(|| obj.get("patch").and_then(Value::as_str))
            .or_else(|| obj.get("command").and_then(Value::as_str))
    });
    super::parse_apply_patch_paths(patch_text?)
}

fn extract_edit_tool_paths(name: &str, tool_input: Option<&Value>) -> Vec<PathBuf> {
    let Some(obj) = tool_input.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for key in ["file_path", "notebook_path", "path"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            push_unique_path(&mut paths, s);
            break;
        }
    }
    if name == "MultiEdit"
        && let Some(edits) = obj.get("edits").and_then(Value::as_array)
    {
        for edit in edits {
            if let Some(s) = edit
                .get("file_path")
                .and_then(Value::as_str)
                .or_else(|| edit.get("path").and_then(Value::as_str))
            {
                push_unique_path(&mut paths, s);
            }
        }
    }
    paths
}

fn push_unique_path(paths: &mut Vec<PathBuf>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let path = PathBuf::from(trimmed);
    if !paths.contains(&path) {
        paths.push(path);
    }
}

fn parse_tool_ok(obj: &Map<String, Value>) -> Option<bool> {
    if let Some(ok) = obj.get("success").and_then(Value::as_bool) {
        return Some(ok);
    }
    if let Some(is_err) = obj.get("is_error").and_then(Value::as_bool) {
        return Some(!is_err);
    }
    let response = obj.get("tool_response")?.as_object()?;
    if response.get("interrupted").and_then(Value::as_bool) == Some(true) {
        return Some(false);
    }
    if let Some(code) = response
        .get("exit_code")
        .and_then(Value::as_i64)
        .or_else(|| {
            response
                .get("metadata")
                .and_then(|m| m.get("exit_code"))
                .and_then(Value::as_i64)
        })
    {
        return Some(code == 0);
    }
    if let Some(is_err) = response
        .get("is_error")
        .and_then(Value::as_bool)
        .or_else(|| response.get("isError").and_then(Value::as_bool))
    {
        return Some(!is_err);
    }
    if let Some(ok) = response
        .get("success")
        .and_then(Value::as_bool)
        .or_else(|| response.get("ok").and_then(Value::as_bool))
    {
        return Some(ok);
    }
    match response.get("status").and_then(Value::as_str) {
        Some("completed" | "success" | "ok") => Some(true),
        Some("failed" | "error" | "denied" | "cancelled" | "canceled") => Some(false),
        _ => None,
    }
}

fn is_background_tool(
    moment: Moment,
    tool_input: Option<&Value>,
    tool_response: Option<&Value>,
) -> bool {
    if let Some(obj) = tool_input.and_then(Value::as_object)
        && (obj.get("run_in_background").and_then(Value::as_bool) == Some(true)
            || obj.get("background").and_then(Value::as_bool) == Some(true))
    {
        return true;
    }

    if moment != Moment::AfterTool {
        return false;
    }

    let Some(resp) = tool_response.and_then(Value::as_object) else {
        return false;
    };
    if resp.get("background").and_then(Value::as_bool) == Some(true)
        || resp.get("running").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    if resp
        .get("backgroundTaskId")
        .and_then(Value::as_str)
        .or_else(|| resp.get("background_task_id").and_then(Value::as_str))
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    let has_exit_code = resp.get("exit_code").is_some_and(|v| !v.is_null())
        || resp
            .get("metadata")
            .and_then(|m| m.get("exit_code"))
            .is_some_and(|v| !v.is_null());
    !has_exit_code && resp.get("process_id").is_some_and(|v| !v.is_null())
}

fn parse_turn_end(obj: &Map<String, Value>, event_name: &str) -> Result<TurnEnd, String> {
    let continued = match obj.get("stop_hook_active") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("stop_hook_active must be a boolean".to_string()),
    };

    let explicit_failure = event_name == "Interrupt"
        || obj.get("interrupted").and_then(Value::as_bool) == Some(true)
        || obj.get("aborted").and_then(Value::as_bool) == Some(true)
        || codex_error_present(obj);
    let active_background = codex_background_active(obj);
    let explicitly_idle = codex_background_idle(obj);

    // Codex's standard Stop payload has no activity inventory. A prior tool
    // event can still provide background evidence to the core via Tool.
    let settled = if explicit_failure || active_background {
        Some(false)
    } else if event_name == "Stop" && explicitly_idle {
        Some(true)
    } else {
        None
    };

    Ok(TurnEnd {
        settled,
        can_continue: event_name == "Stop",
        continued,
    })
}

fn codex_error_present(obj: &Map<String, Value>) -> bool {
    let error = match obj.get("error") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(_) => true,
    };
    error
        || obj.get("is_error").and_then(Value::as_bool) == Some(true)
        || obj.get("success").and_then(Value::as_bool) == Some(false)
}

fn codex_background_active(obj: &Map<String, Value>) -> bool {
    obj.get("fully_idle").and_then(Value::as_bool) == Some(false)
        || obj.get("fullyIdle").and_then(Value::as_bool) == Some(false)
        || [
            "has_background_tasks",
            "has_background_work",
            "background",
            "running",
        ]
        .iter()
        .any(|key| obj.get(*key).and_then(Value::as_bool) == Some(true))
        || obj
            .get("background_tasks")
            .and_then(Value::as_array)
            .is_some_and(|tasks| !tasks.is_empty())
        || ["active_jobs", "active_subagents"].iter().any(|key| {
            obj.get(*key)
                .and_then(Value::as_u64)
                .is_some_and(|count| count > 0)
        })
}

fn codex_background_idle(obj: &Map<String, Value>) -> bool {
    ["fully_idle", "fullyIdle"]
        .iter()
        .any(|key| obj.get(*key).and_then(Value::as_bool) == Some(true))
        || ["has_background_tasks", "has_background_work"]
            .iter()
            .any(|key| obj.get(*key).and_then(Value::as_bool) == Some(false))
        || obj
            .get("background_tasks")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
}
