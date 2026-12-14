//! Antigravity (`agy`) background tool classification, `manage_task` progress
//! parsing, and `run_command` exit-status extraction.

use aigit_host_kit::contract::{TaskState, ToolHoldSpec};
use aigit_host_kit::fields::{self, Obj};
use serde_json::Value;

/// Single-source `BeforeTool` hold table maintained right beside `parse_tool` (L-12).
pub(super) const HOLD_SPEC: ToolHoldSpec = ToolHoldSpec {
    foreground_tools: &[
        "run_command",
        "multi_edit_file",
        "multi_replace_file_content",
    ],
    background_tools: &["schedule", "invoke_subagent", "run_workflow", "swarm"],
    background_bool_keys: &["IsDaemon"],
    whole_file_write_tools: &["write_file", "write_to_file"],
};

/// Parse `manage_task` `PostToolUse` into a generic `(task_id, TaskState)` fact.
pub(super) fn parse_manage_task_update(obj: &Obj) -> Option<(Option<String>, TaskState)> {
    let args = obj
        .get("toolCall")
        .and_then(|c| c.get("args"))
        .and_then(Value::as_object);
    let action = args
        .and_then(|a| a.get("Action"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let task_id = args
        .and_then(|a| a.get("TaskId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let result = obj.get("result").and_then(Value::as_str).unwrap_or("");
    let error = obj.get("error").and_then(Value::as_str).unwrap_or("");
    match action {
        "status" => {
            for line in result.lines().map(str::trim) {
                if line == "Status: RUNNING" {
                    return Some((task_id, TaskState::Running));
                }
                if let Some(st) = line.strip_prefix("Status:") {
                    let st = st.trim();
                    if matches!(st, "DONE" | "CANCELLED" | "CANCELED" | "FAILED" | "ERROR") {
                        let id = task_id.or_else(|| {
                            result
                                .lines()
                                .find_map(|l| l.trim().strip_prefix("Task:").map(str::trim))
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                        });
                        return Some((
                            id.clone(),
                            if id.is_some() {
                                TaskState::Finished
                            } else {
                                TaskState::Unknown
                            },
                        ));
                    }
                }
            }
            Some((task_id, TaskState::Unknown))
        }
        "kill" => {
            let done = result.contains("cancelled")
                || result.contains("canceled")
                || error.contains("task is not running");
            if done && task_id.is_some() {
                Some((task_id, TaskState::Finished))
            } else {
                Some((task_id, TaskState::Unknown))
            }
        }
        "list" => {
            if result.contains("No background tasks are currently running") {
                Some((None, TaskState::Finished))
            } else {
                Some((None, TaskState::Unknown))
            }
        }
        _ => None,
    }
}

/// Classify tool background status as `Option<bool>`:
/// - At `BeforeTool` (`!after`): `None` for async-capable tools that may stay
///   running across `PreInvocation` without emitting `PostToolUse` first
///   (`run_command`, `schedule`, `invoke_subagent`, `run_workflow`, `swarm(add)`);
///   `Some(false)` for strictly foreground tools.
/// - At `AfterTool` (`after`): `Some(true)` if still running in background,
///   `Some(false)` if finished or failed.
pub(super) fn detect_background(name: &str, args: &Obj, obj: &Obj, after: bool) -> Option<bool> {
    if after && (has_non_empty_error(obj) || result_exit_ok(obj) == Some(false)) {
        // A failed background tool launch did not leave work running (M-05).
        return Some(false);
    }
    if !after {
        let async_capable = match name {
            "run_command" | "schedule" | "invoke_subagent" | "run_workflow" => true,
            "swarm" => args.get("action").and_then(Value::as_str) == Some("add"),
            _ => false,
        };
        return if async_capable { None } else { Some(false) };
    }
    Some(match name {
        "run_command" => after_run_command_background(args, obj),
        "schedule" => after_schedule_background(obj),
        "run_workflow" => after_workflow_background(obj),
        "invoke_subagent" => after_subagent_background(obj),
        "swarm" => args.get("action").and_then(Value::as_str) == Some("add"),
        _ => obj
            .get("result")
            .and_then(Value::as_object)
            .is_some_and(object_says_background),
    })
}

fn object_says_background(rmap: &Obj) -> bool {
    rmap.get("background").and_then(Value::as_bool) == Some(true)
        || rmap
            .get("backgroundTaskId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
        || matches!(
            rmap.get("status").and_then(Value::as_str),
            Some("running" | "async_launched" | "launched" | "scheduled")
        )
}

fn after_run_command_background(args: &Obj, obj: &Obj) -> bool {
    let is_daemon = args.get("IsDaemon").and_then(Value::as_bool) == Some(true);
    match obj.get("result") {
        Some(Value::String(s)) => {
            // Inspect `Duration:` ONLY in `result_header(s)` (never inside command output body).
            if header_exit_code(s).is_some()
                || result_header(s).any(|line| line.trim_start().starts_with("Duration:"))
            {
                return false;
            }
            is_daemon
                || result_header(s).any(|line| {
                    line.contains("running in the background") || line.contains("background task")
                })
        }
        Some(Value::Object(rmap)) => {
            if rmap.contains_key("exitCode") || rmap.contains_key("exit_code") {
                return false;
            }
            is_daemon || object_says_background(rmap)
        }
        _ => is_daemon,
    }
}

/// `schedule` fires `PostToolUse` once a timer expires or is cancelled (e.g.
/// `"Duration: 1m30s"` / `"Timer cancelled early..."`); only return `true` if
/// the result explicitly indicates a still-running background schedule (S-08).
fn after_schedule_background(obj: &Obj) -> bool {
    match obj.get("result") {
        Some(Value::String(s)) => {
            let lower = s.to_ascii_lowercase();
            let done = lower.contains("duration:")
                || lower.contains("cancelled")
                || lower.contains("canceled")
                || lower.contains("expired")
                || lower.contains("completed");
            !done
                && (lower.contains("running in the background")
                    || lower.contains("background task")
                    || lower.contains("scheduled"))
        }
        Some(Value::Object(rmap)) => object_says_background(rmap),
        _ => false,
    }
}

/// `run_workflow` with `WaitMsBeforeAsync > 0` may finish synchronously; only
/// treat it as background when the result indicates it is still running (S-08).
fn after_workflow_background(obj: &Obj) -> bool {
    match obj.get("result") {
        Some(Value::String(s)) => {
            let lower = s.to_ascii_lowercase();
            let done = lower.contains("completed")
                || lower.contains("finished")
                || lower.contains("cancelled")
                || lower.contains("canceled")
                || lower.contains("failed");
            !done
                && (lower.contains("running in the background")
                    || lower.contains("background task")
                    || lower.contains("backgrounded")
                    || lower.contains("running asynchronously"))
        }
        Some(Value::Object(rmap)) => object_says_background(rmap),
        _ => false,
    }
}

/// `invoke_subagent` returns asynchronously with a `conversationId` header when
/// running in background, or completed output when finished synchronously.
/// Classify strictly from the result header (first non-empty line), never body text.
fn after_subagent_background(obj: &Obj) -> bool {
    match obj.get("result") {
        Some(Value::String(s)) => {
            let header = s
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("")
                .to_ascii_lowercase();
            let done = header.contains("completed")
                || header.contains("finished")
                || header.contains("cancelled")
                || header.contains("canceled")
                || header.contains("failed")
                || header.starts_with("duration:");
            if done {
                return false;
            }
            header.contains("running in the background")
                || header.contains("background task")
                || header.contains("launched")
                || header.contains("started")
                || header.contains("conversationid")
                || header.contains("conversation_id")
        }
        Some(Value::Object(rmap)) => {
            if matches!(
                rmap.get("status").and_then(Value::as_str),
                Some("completed" | "done" | "finished" | "failed" | "cancelled" | "canceled")
            ) {
                return false;
            }
            object_says_background(rmap)
                || rmap
                    .get("conversationId")
                    .or_else(|| rmap.get("conversation_id"))
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
        }
        _ => false,
    }
}

pub(super) fn determine_tool_ok(name: &str, obj: &Obj, background: Option<bool>) -> Option<bool> {
    if has_non_empty_error(obj) {
        return Some(false);
    }
    if name == "run_command" {
        return (background != Some(true))
            .then(|| result_exit_ok(obj))
            .flatten();
    }
    if let Some(Value::Object(rmap)) = obj.get("result")
        && let Some(code) = rmap
            .get("exitCode")
            .or_else(|| rmap.get("exit_code"))
            .and_then(Value::as_i64)
    {
        return Some(code == 0);
    }
    Some(true)
}

pub(super) fn has_non_empty_error(obj: &Obj) -> bool {
    obj.get("error").is_some_and(fields::has_non_empty_value)
}

/// Lines in a `run_command` string result before the `Command output:` / `Log output:` body.
fn result_header(s: &str) -> impl Iterator<Item = &str> {
    s.lines()
        .map(|line| line.trim_end_matches('\r'))
        .take_while(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("Command output:") && !trimmed.starts_with("Log output:")
        })
}

fn line_exit_code(line: &str) -> Option<i64> {
    let rest = line.trim().strip_prefix("Command exited with code ")?;
    let digits = rest.strip_prefix('-').unwrap_or(rest);
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    if n == 0 {
        return None;
    }
    let len = n + usize::from(rest.starts_with('-'));
    if !rest
        .as_bytes()
        .get(len)
        .is_none_or(|b| *b == b'.' || b.is_ascii_whitespace())
    {
        return None;
    }
    rest.get(..len)?.parse().ok()
}

fn header_exit_code(s: &str) -> Option<i64> {
    result_header(s).find_map(line_exit_code)
}

fn result_exit_ok(obj: &Obj) -> Option<bool> {
    let code: i64 = match obj.get("result")? {
        Value::String(s) => header_exit_code(s)?,
        Value::Object(rmap) => rmap
            .get("exitCode")
            .or_else(|| rmap.get("exit_code"))
            .and_then(Value::as_i64)?,
        _ => return None,
    };
    Some(code == 0)
}
