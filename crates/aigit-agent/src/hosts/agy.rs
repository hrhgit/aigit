//! agy (Antigravity) host adapter.
//!
//! Translates Antigravity `hooks.json` lifecycle payloads (`SessionStart`,
//! `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) into [`HookEvent`]
//! values, and renders core [`Reply`] decisions back into Antigravity's
//! protojson stdout contract.

use crate::contract::{HookEvent, Host, Moment, Output, Reply, Subagent, Tool, TurnEnd};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Agy;

impl Host for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String> {
        let Some(obj) = payload.as_object() else {
            return Err("payload must be a JSON object".into());
        };

        let event_name = resolve_event_name(hook, obj)?;
        let moment = match event_name {
            "SessionStart" => Moment::SessionStart,
            "PreInvocation" => Moment::BeforeModel,
            "PreToolUse" => Moment::BeforeTool,
            "PostToolUse" => Moment::AfterTool,
            "Stop" => Moment::TurnEnd,
            // Other hooks (such as `PostInvocation`) are unused by aigit-agent.
            _ => return Ok(None),
        };

        if moment == Moment::BeforeModel {
            validate_pre_invocation(obj)?;
        }

        let session = parse_optional_string(obj, "conversationId")?;
        let root_session = parse_optional_string(obj, "rootConversationId")?;
        let subagent = match (session.as_deref(), root_session) {
            (Some(session_id), Some(root_id)) if session_id != root_id => Some(Subagent {
                id: session.clone(),
                kind: None,
            }),
            _ => None,
        };
        let cwd = parse_cwd(obj)?;

        let tool = match moment {
            Moment::BeforeTool => Some(parse_tool(obj, false)?),
            Moment::AfterTool => Some(parse_tool(obj, true)?),
            _ => None,
        };

        let turn_end = match moment {
            Moment::TurnEnd => Some(parse_turn_end(obj)?),
            _ => None,
        };

        Ok(Some(HookEvent {
            host: self.name().into(),
            moment,
            hook_name: event_name.into(),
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
            (Moment::BeforeTool, Reply::Deny { .. }) => true,
            (Moment::SessionStart | Moment::BeforeModel, Reply::Context { .. }) => true,
            (Moment::TurnEnd, Reply::Continue { .. }) => event
                .turn_end
                .as_ref()
                .is_some_and(|turn_end| turn_end.can_continue),
            _ => false,
        }
    }

    fn render(&self, event: &HookEvent, reply: &Reply) -> Output {
        if !self.can_reply(event, reply) {
            return noop_output(event.moment == Moment::BeforeTool);
        }

        match (event.moment, reply) {
            (_, Reply::Nothing) => noop_output(event.moment == Moment::BeforeTool),
            (Moment::BeforeTool, Reply::Deny { reason }) => {
                json_output(&json!({ "decision": "deny", "reason": reason }))
            }
            (Moment::SessionStart | Moment::BeforeModel, Reply::Context { text }) => {
                json_output(&json!({
                    "injectSteps": [
                        {
                            "systemMessage": {
                                "systemMessage": text
                            }
                        }
                    ]
                }))
            }
            (Moment::TurnEnd, Reply::Continue { reason }) => {
                json_output(&json!({ "decision": "continue", "reason": reason }))
            }
            _ => noop_output(event.moment == Moment::BeforeTool),
        }
    }

    fn noop(&self, hook: Option<&str>, payload: Option<&Value>) -> Output {
        // The installed command identifies the hook even when stdin is malformed.
        let name = hook
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| payload?.get("hookEventName")?.as_str().map(str::trim));
        noop_output(name == Some("PreToolUse"))
    }
}

fn json_output(value: &Value) -> Output {
    let mut stdout = serde_json::to_string(value).expect("JSON value serialization cannot fail");
    stdout.push('\n');
    Output {
        stdout,
        stderr: String::new(),
        code: 0,
    }
}

/// Antigravity command hooks must write a JSON object on stdout and exit 0.
/// `PreToolUse` requires `"decision": "allow"` to let the call proceed under
/// the next hook or default permission policy without forcing an interactive
/// confirmation prompt (`"ask"`). Other lifecycle hooks take `{}` as no-op.
fn noop_output(before_tool: bool) -> Output {
    if before_tool {
        json_output(&json!({ "decision": "allow" }))
    } else {
        json_output(&json!({}))
    }
}

fn resolve_event_name<'a>(
    hook: Option<&'a str>,
    obj: &'a Map<String, Value>,
) -> Result<&'a str, String> {
    let cli_hook = match hook {
        Some(h) => {
            let trimmed = h.trim();
            if trimmed.is_empty() {
                return Err("hook argument must not be empty".into());
            }
            Some(trimmed)
        }
        None => None,
    };

    let payload_hook = match obj.get("hookEventName") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("hookEventName must not be empty".into());
            }
            Some(trimmed)
        }
        Some(_) => return Err("hookEventName must be a string".into()),
    };

    match (cli_hook, payload_hook) {
        (Some(arg), Some(in_payload)) if arg != in_payload => Err(format!(
            "hook argument '{arg}' does not match payload hookEventName '{in_payload}'"
        )),
        (Some(arg), _) => Ok(arg),
        (None, Some(in_payload)) => Ok(in_payload),
        (None, None) => Err("missing hookEventName in payload and no hook argument given".into()),
    }
}

fn validate_pre_invocation(obj: &Map<String, Value>) -> Result<(), String> {
    match obj.get("invocationNum") {
        None | Some(Value::Null) => Ok(()),
        Some(v) if v.as_u64().is_some() => Ok(()),
        Some(_) => Err("invocationNum must be a non-negative integer".into()),
    }
}

fn parse_optional_string(obj: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn parse_cwd(obj: &Map<String, Value>) -> Result<Option<PathBuf>, String> {
    let direct = parse_optional_string(obj, "cwd")?.map(PathBuf::from);
    let from_workspaces = match obj.get("workspacePaths") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => {
            let mut first = None;
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err("workspacePaths entries must be strings".into());
                };
                if first.is_none() && !s.is_empty() {
                    first = Some(PathBuf::from(s));
                }
            }
            first
        }
        Some(_) => return Err("workspacePaths must be an array of strings".into()),
    };
    Ok(direct.or(from_workspaces))
}

fn parse_tool(obj: &Map<String, Value>, after: bool) -> Result<Tool, String> {
    let Some(call_val) = obj.get("toolCall") else {
        return Err("missing toolCall in tool hook payload".into());
    };
    let Some(call) = call_val.as_object() else {
        return Err("toolCall must be an object".into());
    };

    let name = match call.get("name") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        _ => return Err("toolCall.name must be a non-empty string".into()),
    };

    let id = parse_optional_string(call, "id")?;

    let empty_args = Map::new();
    let args = match call.get("args") {
        None | Some(Value::Null) => &empty_args,
        Some(Value::Object(map)) => map,
        Some(_) => return Err("toolCall.args must be an object".into()),
    };

    let writes = classify_tool_writes(&name, args);
    let command = extract_shell_command(&name, args)?;
    let background = detect_background(&name, args, obj, after);
    let ok = if after {
        determine_tool_ok(&name, obj, background)
    } else {
        None
    };

    Ok(Tool {
        name,
        id,
        writes,
        command,
        ok,
        background,
    })
}

fn classify_tool_writes(name: &str, args: &Map<String, Value>) -> Option<Vec<PathBuf>> {
    if is_known_write_tool(name) {
        let paths = extract_write_paths(name, args);
        if paths.is_empty() {
            // Known file-modifying tool without an extractable path: return None
            // so the core falls back to a full workspace scan instead of assuming
            // zero files were modified.
            None
        } else {
            Some(paths)
        }
    } else if is_known_readonly_tool(name, args) {
        Some(Vec::new())
    } else {
        None
    }
}

fn is_known_write_tool(name: &str) -> bool {
    matches!(
        name,
        "edit_file"
            | "write_file"
            | "write_to_file"
            | "multi_edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "delete_file"
    )
}

fn is_known_readonly_tool(name: &str, args: &Map<String, Value>) -> bool {
    match name {
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "list_dir"
        | "find_by_name" | "grep_search" | "code_search" | "search_web" | "read_url_content"
        | "list_resources" | "read_resource" | "ask_question" | "update_steps"
        | "define_subagent" | "schedule" => true,
        "manage_task" => matches!(
            args.get("Action").and_then(Value::as_str),
            Some("list" | "status")
        ),
        "manage_subagents" => args.get("Action").and_then(Value::as_str) == Some("list"),
        _ => false,
    }
}

fn extract_write_paths(name: &str, args: &Map<String, Value>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut push_unique = |s: &str| {
        if !s.is_empty() {
            let p = PathBuf::from(s);
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
    };

    if let Some(single) = first_path_in_map(args) {
        push_unique(single);
    }

    if name == "multi_edit_file" {
        for key in ["Edits", "edits"] {
            if let Some(Value::Array(items)) = args.get(key) {
                for item in items {
                    if let Some(edit_obj) = item.as_object()
                        && let Some(p) = first_path_in_map(edit_obj)
                    {
                        push_unique(p);
                    }
                }
            }
        }
    }

    paths
}

fn first_path_in_map(map: &Map<String, Value>) -> Option<&str> {
    for key in ["Path", "TargetFile", "file_path", "path"] {
        if let Some(s) = map.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s);
        }
    }
    None
}

fn extract_shell_command(name: &str, args: &Map<String, Value>) -> Result<Option<String>, String> {
    if name != "run_command" {
        return Ok(None);
    }
    match args.get("CommandLine").or_else(|| args.get("command")) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err("run_command CommandLine must be a string".into()),
    }
}

fn detect_background(
    name: &str,
    args: &Map<String, Value>,
    obj: &Map<String, Value>,
    after: bool,
) -> bool {
    let from_call = match name {
        "run_command" => args.get("IsDaemon").and_then(Value::as_bool) == Some(true),
        "schedule" | "invoke_subagent" => true,
        "swarm" => args.get("action").and_then(Value::as_str) == Some("add"),
        _ => false,
    };
    if from_call {
        return true;
    }
    if !after {
        return false;
    }

    match obj.get("result") {
        Some(Value::String(s)) if name == "run_command" => {
            !s.starts_with("Command exited with code ")
                && (s.contains("running in the background") || s.contains("background task"))
        }
        Some(Value::Object(rmap)) => {
            rmap.get("background").and_then(Value::as_bool) == Some(true)
                || rmap
                    .get("backgroundTaskId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        }
        _ => false,
    }
}

fn determine_tool_ok(name: &str, obj: &Map<String, Value>, background: bool) -> Option<bool> {
    if has_non_empty_error(obj) {
        return Some(false);
    }

    if let Some(exit_ok) = extract_result_exit_ok(obj) {
        return Some(exit_ok);
    }

    if name == "run_command" && background {
        // A backgrounded shell command has not exited yet when PostToolUse fires.
        return None;
    }

    Some(true)
}

fn has_non_empty_error(obj: &Map<String, Value>) -> bool {
    match obj.get("error") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(_) => true,
    }
}

fn extract_result_exit_ok(obj: &Map<String, Value>) -> Option<bool> {
    match obj.get("result") {
        Some(Value::String(s)) => {
            let rest = s.strip_prefix("Command exited with code ")?;
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '-')
                .unwrap_or(rest.len());
            let code: i64 = rest.get(..end)?.parse().ok()?;
            Some(code == 0)
        }
        Some(Value::Object(rmap)) => {
            let code = rmap
                .get("exitCode")
                .or_else(|| rmap.get("exit_code"))
                .and_then(Value::as_i64)?;
            Some(code == 0)
        }
        _ => None,
    }
}

fn parse_turn_end(obj: &Map<String, Value>) -> Result<TurnEnd, String> {
    let continued = match obj.get("continuationActive") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("continuationActive must be a boolean".into()),
    };

    let normal_reason = match obj.get("terminationReason") {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) if reason.is_empty() => None,
        Some(Value::String(reason)) => Some(reason == "NO_TOOL_CALL"),
        Some(_) => return Err("terminationReason must be a string".into()),
    };

    let fully_idle = match obj.get("fullyIdle") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err("fullyIdle must be a boolean".into()),
    };

    let settled =
        if normal_reason == Some(false) || fully_idle == Some(false) || has_non_empty_error(obj) {
            Some(false)
        } else if normal_reason == Some(true) && fully_idle == Some(true) {
            Some(true)
        } else {
            None
        };

    Ok(TurnEnd {
        settled,
        can_continue: true,
        continued,
    })
}
