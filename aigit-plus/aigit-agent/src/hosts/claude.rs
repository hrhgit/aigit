//! Claude Code host adapter.
//!
//! Translates Claude Code hook payloads (`SessionStart`, `UserPromptSubmit`,
//! `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`) to and from the
//! unified `aigit-agent` contract (`crate::contract`).

use crate::contract::{HookEvent, Host, Moment, Output, Reply, Subagent, Tool, TurnEnd};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Claude;

#[derive(Clone, Copy)]
enum ToolPhase {
    Before,
    After { failed: bool },
}

impl Host for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String> {
        let obj = payload
            .as_object()
            .ok_or_else(|| "hook payload must be a JSON object".to_string())?;

        let event_name = resolve_event_name(obj, hook)?;

        let (moment, tool_phase) = match event_name {
            "SessionStart" => (Moment::SessionStart, None),
            "UserPromptSubmit" => (Moment::TurnStart, None),
            "PreToolUse" => (Moment::BeforeTool, Some(ToolPhase::Before)),
            "PostToolUse" => (Moment::AfterTool, Some(ToolPhase::After { failed: false })),
            "PostToolUseFailure" => (Moment::AfterTool, Some(ToolPhase::After { failed: true })),
            "Stop" | "StopFailure" => (Moment::TurnEnd, None),
            "SessionEnd" => (Moment::SessionEnd, None),
            _ => return Ok(None),
        };

        let session = optional_non_empty_string(obj, "session_id")?;
        let cwd = optional_non_empty_string(obj, "cwd")?.map(PathBuf::from);
        let subagent_id = optional_non_empty_string(obj, "agent_id")?;
        let subagent = match subagent_id {
            Some(id) => Some(Subagent {
                id: Some(id),
                kind: optional_non_empty_string(obj, "agent_type")?,
            }),
            None => None,
        };

        let tool = match tool_phase {
            Some(phase) => Some(parse_tool(obj, phase)?),
            None => None,
        };

        let turn_end = match moment {
            Moment::TurnEnd => Some(parse_turn_end(obj, event_name)?),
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
            (
                Moment::SessionStart | Moment::TurnStart | Moment::BeforeTool | Moment::AfterTool,
                Reply::Context { .. },
            ) => true,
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
            (_, Reply::Nothing) => return Output::quiet(),
            (Moment::BeforeTool, Reply::Deny { reason }) => json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                }
            }),
            (Moment::SessionStart, Reply::Context { text }) => {
                additional_context("SessionStart", text)
            }
            (Moment::TurnStart, Reply::Context { text }) => {
                additional_context("UserPromptSubmit", text)
            }
            (Moment::BeforeTool, Reply::Context { text }) => additional_context("PreToolUse", text),
            (Moment::AfterTool, Reply::Context { text }) => {
                let event_name = match event.hook_name.as_str() {
                    "PostToolUseFailure" => "PostToolUseFailure",
                    _ => "PostToolUse",
                };
                additional_context(event_name, text)
            }
            (Moment::TurnEnd, Reply::Continue { reason }) => json!({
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

fn additional_context(event_name: &str, text: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": event_name,
            "additionalContext": text,
        }
    })
}

fn resolve_event_name<'a>(
    obj: &'a Map<String, Value>,
    hook: Option<&'a str>,
) -> Result<&'a str, String> {
    match obj.get("hook_event_name") {
        Some(Value::String(name)) => {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                Err("hook_event_name must not be empty".into())
            } else {
                Ok(trimmed)
            }
        }
        Some(Value::Null) | None => hook
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "missing hook_event_name".to_string()),
        Some(_) => Err("hook_event_name must be a string".into()),
    }
}

fn optional_non_empty_string(
    obj: &Map<String, Value>,
    field: &str,
) -> Result<Option<String>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            if value.is_empty() {
                Ok(None)
            } else {
                Ok(Some(value.clone()))
            }
        }
        Some(_) => Err(format!("{field} must be a string")),
    }
}

fn optional_bool(obj: &Map<String, Value>, field: &str) -> Result<Option<bool>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("{field} must be a boolean")),
    }
}

fn parse_tool(obj: &Map<String, Value>, phase: ToolPhase) -> Result<Tool, String> {
    let name = match obj.get("tool_name") {
        Some(Value::String(name)) if !name.trim().is_empty() => name.clone(),
        Some(Value::String(_)) | None | Some(Value::Null) => {
            return Err("missing tool_name".into());
        }
        Some(_) => return Err("tool_name must be a string".into()),
    };

    let id = optional_non_empty_string(obj, "tool_use_id")?;

    let tool_input = match obj.get("tool_input") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err("tool_input must be a JSON object".into()),
    };

    let writes = tool_writes(&name, tool_input)?;

    let command = if is_shell_tool(&name) {
        match tool_input {
            Some(input) => optional_non_empty_string(input, "command")?,
            None => None,
        }
    } else {
        None
    };

    let input_bg = match tool_input {
        Some(input) => optional_bool(input, "run_in_background")?.unwrap_or(false),
        None => false,
    };

    let background = match phase {
        ToolPhase::Before => input_bg || name == "Monitor",
        ToolPhase::After { failed: true } => false,
        ToolPhase::After { failed: false } => {
            input_bg || name == "Monitor" || response_indicates_background(obj.get("tool_response"))
        }
    };

    let ok = match phase {
        ToolPhase::Before => None,
        ToolPhase::After { failed: true } => Some(false),
        ToolPhase::After { failed: false } => {
            post_tool_ok(&name, background, obj.get("tool_response"))
        }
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

fn parse_turn_end(obj: &Map<String, Value>, event_name: &str) -> Result<TurnEnd, String> {
    let continued = optional_bool(obj, "stop_hook_active")?.unwrap_or(false);
    let background_tasks = match obj.get("background_tasks") {
        Some(Value::Array(tasks)) => Some(tasks.is_empty()),
        None | Some(Value::Null) => None,
        Some(_) => return Err("background_tasks must be an array".into()),
    };
    let settled = if event_name == "StopFailure" {
        Some(false)
    } else {
        background_tasks
    };
    Ok(TurnEnd {
        settled,
        can_continue: event_name == "Stop",
        continued,
    })
}

fn is_shell_tool(name: &str) -> bool {
    matches!(name, "Bash" | "PowerShell" | "Monitor")
}

fn is_read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "Read"
            | "Glob"
            | "Grep"
            | "LS"
            | "WebFetch"
            | "WebSearch"
            | "LSP"
            | "AskUserQuestion"
            | "TodoRead"
            | "TodoWrite"
            | "TaskCreate"
            | "TaskGet"
            | "TaskList"
            | "TaskUpdate"
            | "TaskStop"
            | "TaskOutput"
            | "EnterPlanMode"
            | "ExitPlanMode"
            | "ToolSearch"
            | "WaitForMcpServers"
            | "ListMcpResourcesTool"
            | "ReadMcpResourceTool"
            | "ListAgents"
            | "SendMessage"
            | "CronCreate"
            | "CronDelete"
            | "CronList"
            | "ScheduleWakeup"
            | "PushNotification"
            | "ReportFindings"
            | "SendFeedback"
            | "EndConversation"
            | "ListPlugins"
            | "ListSkills"
            | "SearchPlugins"
            | "SearchSkills"
            | "SuggestPluginInstall"
            | "SuggestSkills"
            | "propose_skills"
            | "Artifact"
            | "SendUserFile"
            | "ShareOnboardingGuide"
            | "SubagentHandback"
            | "RemoteTrigger"
    )
}

fn is_builtin_tool(name: &str) -> bool {
    is_read_only_tool(name)
        || is_shell_tool(name)
        || matches!(
            name,
            "Edit"
                | "Write"
                | "MultiEdit"
                | "NotebookEdit"
                | "Agent"
                | "Task"
                | "Workflow"
                | "REPL"
                | "Skill"
                | "EnterWorktree"
                | "ExitWorktree"
        )
}

fn tool_writes(
    name: &str,
    tool_input: Option<&Map<String, Value>>,
) -> Result<Option<Vec<PathBuf>>, String> {
    match name {
        "Edit" | "Write" | "MultiEdit" => {
            let path = match tool_input {
                Some(input) => optional_non_empty_string(input, "file_path")?,
                None => None,
            };
            Ok(path.map(|p| vec![PathBuf::from(p)]))
        }
        "NotebookEdit" => {
            let path = match tool_input {
                Some(input) => match optional_non_empty_string(input, "notebook_path")? {
                    Some(p) => Some(p),
                    None => optional_non_empty_string(input, "file_path")?,
                },
                None => None,
            };
            Ok(path.map(|p| vec![PathBuf::from(p)]))
        }
        _ if is_read_only_tool(name) => Ok(Some(Vec::new())),
        _ => Ok(None),
    }
}

fn response_indicates_background(response: Option<&Value>) -> bool {
    let Some(Value::Object(map)) = response else {
        return false;
    };
    let has_bg_task_id = match map.get("backgroundTaskId") {
        Some(Value::String(id)) => !id.is_empty(),
        Some(value) if !value.is_null() => true,
        _ => false,
    };
    let backgrounded_by_user = map.get("backgroundedByUser") == Some(&Value::Bool(true));
    let timed_out_to_bg = map.get("timedOutAfterMs").is_some_and(|v| !v.is_null());
    let async_status = matches!(
        map.get("status").and_then(Value::as_str),
        Some("async_launched" | "remote_launched")
    );
    has_bg_task_id || backgrounded_by_user || timed_out_to_bg || async_status
}

fn post_tool_ok(name: &str, background: bool, response: Option<&Value>) -> Option<bool> {
    if background {
        return None;
    }
    let response = response.filter(|v| !v.is_null())?;

    if let Some(map) = response.as_object() {
        if map.get("interrupted") == Some(&Value::Bool(true))
            || map.get("is_error") == Some(&Value::Bool(true))
            || map.get("isError") == Some(&Value::Bool(true))
        {
            return Some(false);
        }
        let exit_code = map
            .get("exit_code")
            .and_then(Value::as_i64)
            .or_else(|| map.get("metadata")?.get("exit_code")?.as_i64());
        if let Some(code) = exit_code {
            return Some(code == 0);
        }
        if matches!(name, "Bash" | "PowerShell") {
            // Foreground Claude Code Bash/PowerShell responses omit `exit_code`;
            // PostToolUse runs on successful tool calls and carries `stdout` and
            // `interrupted: false`.
            return if map.get("stdout").is_some_and(Value::is_string)
                && map.get("interrupted") == Some(&Value::Bool(false))
            {
                Some(true)
            } else {
                None
            };
        }
        return Some(true);
    }

    if response.is_string() {
        // Built-in tools return structured objects on success; a string
        // `tool_response` indicates a failed call delivered to a managed
        // PostToolUse hook. MCP tools may return plain strings on success.
        return Some(!is_builtin_tool(name));
    }

    Some(true)
}
