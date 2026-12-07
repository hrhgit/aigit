//! DeepSeek Harness (`dsh`) adapter.
//!
//! `dsh` exposes in-process Cordis events (`agent/created`, `agent/pre-step`,
//! `tools/pre-execute`, `tools/post-execute`, `agent/turn-stopping`, and
//! `session/event`, `session/disposed`). The companion bundle in `packages/dsh/`
//! forwards each moment as JSON on stdin to `aigit-agent hook dsh <hook>` and
//! applies the JSON action printed on stdout.

use crate::contract::{HookEvent, Host, Moment, Output, Reply, Subagent, Tool, TurnEnd};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Dsh;

impl Host for Dsh {
    fn name(&self) -> &'static str {
        "dsh"
    }

    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String> {
        let obj = payload
            .as_object()
            .ok_or_else(|| "payload must be a JSON object".to_string())?;

        let hook_name = resolve_hook_name(hook, obj)?;
        let Some(moment) = resolve_moment(hook_name, obj)? else {
            return Ok(None);
        };

        let session = optional_non_empty_string(obj, "session_id")?
            .or(optional_non_empty_string(obj, "session")?);
        let subagent = match obj.get("subagent") {
            None | Some(Value::Null) => None,
            Some(Value::Object(actor)) => {
                let id = optional_non_empty_string(actor, "id")?;
                let kind = optional_non_empty_string(actor, "kind")?;
                Some(Subagent { id, kind })
            }
            Some(_) => return Err("subagent must be an object".into()),
        };
        let cwd = optional_non_empty_string(obj, "cwd")?.map(PathBuf::from);

        let tool = match moment {
            Moment::BeforeTool => Some(parse_tool(obj, false)?),
            Moment::AfterTool => Some(parse_tool(obj, true)?),
            _ => None,
        };

        let turn_end = match moment {
            Moment::TurnEnd => Some(parse_turn_end(obj, hook_name)?),
            _ => None,
        };

        Ok(Some(HookEvent {
            host: self.name().to_string(),
            moment,
            hook_name: hook_name.into(),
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
                Moment::SessionStart
                | Moment::TurnStart
                | Moment::BeforeModel
                | Moment::BeforeTool
                | Moment::AfterTool,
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
        let body = match reply {
            Reply::Nothing => return Output::quiet(),
            Reply::Deny { reason } => json!({
                "action": "deny",
                "reason": reason,
            }),
            Reply::Context { text } => json!({
                "action": "context",
                "text": text,
            }),
            Reply::Continue { reason } => json!({
                "action": "continue",
                "reason": reason,
            }),
        };
        Output {
            stdout: format!("{body}\n"),
            stderr: String::new(),
            code: 0,
        }
    }
}

fn resolve_hook_name<'a>(
    cli_hook: Option<&'a str>,
    obj: &'a Map<String, Value>,
) -> Result<&'a str, String> {
    let cli = match cli_hook {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("hook name on command line must not be empty".into());
            }
            Some(trimmed)
        }
        None => None,
    };

    let body = match obj.get("hook").or_else(|| obj.get("event")) {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err("hook field in payload must not be empty".into());
            }
            Some(trimmed)
        }
        Some(_) => return Err("hook field in payload must be a string".into()),
    };

    match (cli, body) {
        (Some(c), Some(b)) => {
            if c != b && canonical_hook_family(c) != canonical_hook_family(b) {
                return Err(format!(
                    "command-line hook '{c}' does not match payload hook '{b}'"
                ));
            }
            Ok(c)
        }
        (Some(c), None) => Ok(c),
        (None, Some(b)) => Ok(b),
        (None, None) => Err("missing hook name".into()),
    }
}

fn canonical_hook_family(name: &str) -> &str {
    match name {
        "session-start" | "agent/created" | "compaction/end" => "session-start",
        "session-end" | "session/disposed" => "session-end",
        "turn-start" => "turn-start",
        "before-model" => "before-model",
        "agent/pre-step" => "pre-step",
        "before-tool" | "tools/pre-execute" => "before-tool",
        "after-tool" | "tools/post-execute" => "after-tool",
        "turn-end" | "agent/turn-stopping" | "turn/end" => "turn-end",
        other => other,
    }
}

fn resolve_moment(hook_name: &str, obj: &Map<String, Value>) -> Result<Option<Moment>, String> {
    match hook_name {
        "session-start" | "agent/created" => Ok(Some(Moment::SessionStart)),
        "session-end" | "session/disposed" => Ok(Some(Moment::SessionEnd)),
        "compaction/end" => {
            if obj.get("error").is_some_and(|v| !v.is_null()) {
                return Ok(None);
            }
            Ok(Some(Moment::SessionStart))
        }
        "turn-start" => {
            if let Some(step) = optional_step(obj)?
                && step != 1
            {
                return Err(format!("turn-start expects step 1, got {step}"));
            }
            Ok(Some(Moment::TurnStart))
        }
        "before-model" => {
            if let Some(step) = optional_step(obj)?
                && step < 2
            {
                return Err(format!("before-model expects step >= 2, got {step}"));
            }
            Ok(Some(Moment::BeforeModel))
        }
        "agent/pre-step" => match optional_step(obj)? {
            None | Some(1) => Ok(Some(Moment::TurnStart)),
            Some(_) => Ok(Some(Moment::BeforeModel)),
        },
        "before-tool" | "tools/pre-execute" => Ok(Some(Moment::BeforeTool)),
        "after-tool" | "tools/post-execute" => Ok(Some(Moment::AfterTool)),
        "turn-end" | "agent/turn-stopping" | "turn/end" => Ok(Some(Moment::TurnEnd)),
        _ => Ok(None),
    }
}

fn optional_step(obj: &Map<String, Value>) -> Result<Option<u64>, String> {
    match obj.get("step") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let step = n
                .as_u64()
                .ok_or_else(|| "step must be a positive integer".to_string())?;
            if step == 0 {
                return Err("step must be >= 1".into());
            }
            Ok(Some(step))
        }
        Some(_) => Err("step must be a positive integer".into()),
    }
}

fn optional_non_empty_string(
    obj: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.is_empty() {
                Ok(None)
            } else {
                Ok(Some(s.clone()))
            }
        }
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn optional_bool(obj: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("{key} must be a boolean")),
    }
}

fn optional_u64(obj: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{key} must be a non-negative integer")),
        Some(_) => Err(format!("{key} must be a non-negative integer")),
    }
}

fn parse_tool(obj: &Map<String, Value>, after: bool) -> Result<Tool, String> {
    let name = optional_non_empty_string(obj, "tool_name")?
        .or(optional_non_empty_string(obj, "name")?)
        .ok_or_else(|| "missing tool_name".to_string())?;

    let id = optional_non_empty_string(obj, "call_id")?
        .or(optional_non_empty_string(obj, "tool_call_id")?);

    let args = match obj.get("tool_input").or_else(|| obj.get("arguments")) {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err("tool_input must be a JSON object".into()),
    };

    let writes = classify_writes(&name, args)?;
    let command = extract_command(&name, args)?;
    let requested_bg = is_background_request(&name, args)?;

    let (ok, background) = if after {
        classify_after_tool(&name, requested_bg, obj)?
    } else {
        (None, requested_bg)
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

fn classify_writes(
    tool_name: &str,
    args: Option<&Map<String, Value>>,
) -> Result<Option<Vec<PathBuf>>, String> {
    match tool_name {
        "write" | "edit" => {
            let Some(args) = args else {
                return Ok(None);
            };
            let path = optional_non_empty_string(args, "file_path")?
                .or(optional_non_empty_string(args, "path")?);
            Ok(path.map(|p| vec![PathBuf::from(p)]))
        }
        "str_replace_editor" => {
            let Some(args) = args else {
                return Ok(None);
            };
            let Some(cmd) = optional_non_empty_string(args, "command")? else {
                return Ok(None);
            };
            match cmd.as_str() {
                "view" => Ok(Some(vec![])),
                "create" | "str_replace" | "insert" => {
                    let path = optional_non_empty_string(args, "path")?
                        .or(optional_non_empty_string(args, "file_path")?);
                    Ok(path.map(|p| vec![PathBuf::from(p)]))
                }
                _ => Ok(None),
            }
        }
        "apply_patch" => {
            let Some(args) = args else {
                return Ok(None);
            };
            let patch = optional_non_empty_string(args, "input")?
                .or(optional_non_empty_string(args, "patch")?);
            Ok(patch.as_deref().and_then(super::parse_apply_patch_paths))
        }
        name if is_known_non_writing_tool(name) => Ok(Some(vec![])),
        _ => Ok(None),
    }
}

/// Tools shipped in `dsh` (`@deepseek-ai/dsh-tool-*`) that never write workspace files.
fn is_known_non_writing_tool(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "read_image"
            | "glob"
            | "grep"
            | "working_directory"
            | "todo_write"
            | "ask_user_question"
            | "present"
            | "skill"
            | "web_search"
            | "web_fetch"
            | "job_output"
            | "job_list"
            | "job_kill"
            | "terminal_read"
            | "terminal_list"
            | "get_goal"
            | "create_goal"
            | "update_goal"
            | "schedule_create"
            | "schedule_list"
            | "schedule_view"
            | "schedule_edit"
            | "session_search"
            | "session_event_search"
            | "session_trace"
            | "session_event_trace"
            | "session_event_read"
            | "cordis_inspect_list"
            | "cordis_inspect_query"
            | "load_workspace_dependencies"
            | "list_agents"
            | "list_subagent_models"
            | "team_task_create"
            | "team_task_list"
            | "team_task_get"
            | "team_task_update"
    )
}

fn extract_command(
    tool_name: &str,
    args: Option<&Map<String, Value>>,
) -> Result<Option<String>, String> {
    let Some(args) = args else {
        return Ok(None);
    };
    match tool_name {
        "bash" | "pwsh" => optional_non_empty_string(args, "command"),
        "terminal_send" => {
            if optional_bool(args, "submit")? == Some(false) {
                Ok(None)
            } else {
                optional_non_empty_string(args, "text")
            }
        }
        _ => Ok(None),
    }
}

fn is_background_request(
    tool_name: &str,
    args: Option<&Map<String, Value>>,
) -> Result<bool, String> {
    if let Some(args) = args
        && optional_bool(args, "run_in_background")? == Some(true)
    {
        return Ok(true);
    }
    Ok(matches!(
        tool_name,
        "subagent" | "subagent_fork" | "subagent_claude_code" | "subagent_codex"
    ))
}

fn classify_after_tool(
    tool_name: &str,
    requested_bg: bool,
    obj: &Map<String, Value>,
) -> Result<(Option<bool>, bool), String> {
    let result_obj = match obj.get("tool_result").or_else(|| obj.get("result")) {
        None | Some(Value::Null) => {
            if let Some(is_err) = optional_bool(obj, "is_error")? {
                return Ok((Some(!is_err), !is_err && requested_bg));
            }
            return Ok((None, requested_bg));
        }
        Some(Value::Object(map)) => map,
        Some(_) => return Err("tool_result must be a JSON object".into()),
    };

    let is_error = optional_bool(result_obj, "is_error")?
        .or(optional_bool(result_obj, "isError")?)
        .or(optional_bool(obj, "is_error")?);

    if is_error == Some(true) {
        return Ok((Some(false), false));
    }

    let detail = result_obj
        .get("value")
        .filter(|v| !v.is_null())
        .or_else(|| result_obj.get("meta").filter(|v| !v.is_null()));

    if let Some(Value::Object(val)) = detail {
        match val.get("kind").and_then(Value::as_str) {
            Some("activation") => return Ok((Some(true), true)),
            Some("background" | "promoted") => return Ok((None, true)),
            Some("foreground") => {
                if val.contains_key("exitCode") {
                    let exit_ok = val.get("exitCode").and_then(Value::as_i64) == Some(0);
                    let timed_out = val
                        .get("timedOut")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let aborted = val.get("aborted").and_then(Value::as_bool).unwrap_or(false);
                    let stopped = val.get("stopped").is_some_and(|v| !v.is_null());
                    let sandbox_bad =
                        val.get("sandbox")
                            .and_then(Value::as_object)
                            .is_some_and(|s| {
                                s.get("denied").and_then(Value::as_bool).unwrap_or(false)
                                    || s.get("runnerFailed")
                                        .and_then(Value::as_bool)
                                        .unwrap_or(false)
                            });
                    return Ok((
                        Some(exit_ok && !timed_out && !aborted && !stopped && !sandbox_bad),
                        false,
                    ));
                }
                if val.contains_key("waitReason") {
                    if let Some(status) = val.get("sessionStatus").and_then(Value::as_object)
                        && status.get("kind").and_then(Value::as_str) == Some("exited")
                    {
                        let clean = status.get("exitCode").and_then(Value::as_i64) == Some(0)
                            && status.get("signal").is_none_or(Value::is_null);
                        return Ok((Some(clean), false));
                    }
                    return Ok((None, false));
                }
                return Ok((None, false));
            }
            _ => {}
        }

        if val.get("phase").and_then(Value::as_str) == Some("commit") {
            let cancelled = val
                .get("cancelled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let all_completed = val
                .get("operations")
                .and_then(Value::as_array)
                .is_none_or(|ops| {
                    ops.iter()
                        .all(|op| op.get("status").and_then(Value::as_str) == Some("completed"))
                });
            return Ok((Some(!cancelled && all_completed), false));
        }
    }

    if matches!(tool_name, "bash" | "pwsh") {
        let status_text = detail
            .and_then(Value::as_str)
            .or_else(|| result_obj.get("status_tail").and_then(Value::as_str));
        if let Some(text) = status_text {
            return Ok((classify_persistent_shell_output(text), false));
        }
        if is_error == Some(false) && !requested_bg && detail.is_none() {
            return Ok((None, false));
        }
    }

    match is_error {
        Some(false) => Ok((Some(true), requested_bg)),
        Some(true) => Ok((Some(false), false)),
        None => Ok((None, requested_bg)),
    }
}

/// Persistent `bash`/`pwsh` (`@deepseek-ai/dsh-tool-bash-persistent`,
/// `@deepseek-ai/dsh-tool-pwsh-persistent`) returns a string with a trailing
/// exit status marker instead of a structured `{ kind, exitCode }` object.
fn classify_persistent_shell_output(text: &str) -> Option<bool> {
    let marker = text.trim_end().lines().last()?;
    if marker == "[Command timed out or OOM]" || marker.starts_with("[shell killed by signal:") {
        return Some(false);
    }
    let code = marker
        .strip_prefix("[Command finished with exit code ")
        .or_else(|| marker.strip_prefix("[shell exited: code "))?;
    Some(code.strip_suffix(']')?.parse::<i32>().ok()? == 0)
}

fn parse_turn_end(obj: &Map<String, Value>, hook_name: &str) -> Result<TurnEnd, String> {
    let continued = optional_bool(obj, "continued")?.unwrap_or(false);
    let aborted = optional_bool(obj, "aborted")?;
    let has_bg = optional_bool(obj, "has_background_work")?;
    let active_jobs = optional_u64(obj, "active_jobs")?;
    let active_subagents = optional_u64(obj, "active_subagents")?;

    let reason_settled = match obj.get("stop_reason").or_else(|| obj.get("reason")) {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) => known_stop_reason_settled(reason),
        Some(Value::Object(map)) => {
            let kind = map
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| "stop_reason.kind must be a string".to_string())?;
            known_stop_reason_settled(kind)
        }
        Some(_) => return Err("stop_reason must be a string or JSON object".into()),
    };

    let has_error = obj.get("error").is_some_and(value_is_non_empty);
    let has_active_work = active_jobs.is_some_and(|count| count > 0)
        || active_subagents.is_some_and(|count| count > 0);
    let known_not_settled = reason_settled == Some(false)
        || aborted == Some(true)
        || has_bg == Some(true)
        || has_active_work
        || has_error;
    let settled = if known_not_settled {
        Some(false)
    } else if reason_settled == Some(true) && active_jobs == Some(0) && active_subagents == Some(0)
    {
        Some(true)
    } else {
        None
    };

    let can_continue = match obj.get("dsh_event").and_then(Value::as_str) {
        Some("agent/turn-stopping") => true,
        Some("turn/end") => false,
        _ => {
            hook_name == "agent/turn-stopping"
                || obj.get("hook").and_then(Value::as_str) == Some("agent/turn-stopping")
        }
    };

    Ok(TurnEnd {
        settled,
        can_continue,
        continued,
    })
}

fn known_stop_reason_settled(reason: &str) -> Option<bool> {
    match reason {
        "completed" => Some(true),
        "aborted" | "error" | "blocked" | "max-tokens" | "interrupted" | "forked" => Some(false),
        _ => None,
    }
}

fn value_is_non_empty(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.trim().is_empty(),
        Value::Array(values) => !values.is_empty(),
        Value::Object(values) => !values.is_empty(),
        Value::Number(_) => true,
    }
}
