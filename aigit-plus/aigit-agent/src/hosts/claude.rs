//! Claude Code host adapter.
//!
//! Translates Claude Code hook payloads (`SessionStart`, `UserPromptSubmit`,
//! `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Stop`) to and from the
//! unified `aigit-agent` contract (`crate::contract`).

mod wake;

use super::{Obj, exit_code, listed, object, opt_bool, opt_str};
use crate::contract::{HookEvent, Host, Moment, Reply, Tool, TurnEnd, TurnOutcome, WakeCall};
use serde_json::Value;
use std::path::PathBuf;

pub struct Claude;

impl Host for Claude {
    fn name(&self) -> &'static str {
        "claude"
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
        super::lineage::claude(&mut actor, &event.raw)?;
        Some((actor.parent, actor.parent_is_root))
    }

    fn before_tool_needles(&self) -> &'static [&'static [u8]] {
        BEFORE_TOOL_NEEDLES
    }

    fn needs_foreground_hold(&self, tool: &Tool) -> bool {
        matches!(
            tool.name.as_str(),
            "Bash" | "PowerShell" | "MultiEdit" | "REPL"
        )
    }

    fn context_at(&self) -> &'static [Moment] {
        &[
            Moment::SessionStart,
            Moment::TurnStart,
            Moment::BeforeTool,
            Moment::AfterTool,
        ]
    }

    fn body(&self, event: &HookEvent, reply: &Reply) -> Option<Value> {
        let failure = event.hook_name == "PostToolUseFailure";
        super::hook_output(event.moment, reply, failure)
    }

    fn can_wake(&self) -> bool {
        true
    }

    fn wake_checks_idle(&self) -> bool {
        true
    }

    fn wake_address(&self, _event: &HookEvent) -> Option<String> {
        wake::wake_address()
    }

    fn wake(&self, call: &WakeCall) -> Result<(), String> {
        wake::wake(call.session, call.address, call.text)
    }
}

/// Byte needles in Claude `PreToolUse` stdin that need parsing: background
/// launches (`run_in_background`, `Monitor`) and foreground-held shell /
/// multi-file tools (`Bash`, `PowerShell`, `MultiEdit`, `REPL`). Maintained
/// right beside [`parse_tool`] (M-05).
const BEFORE_TOOL_NEEDLES: &[&[u8]] = &[
    b"run_in_background",
    b"\"Monitor\"",
    b"\"Bash\"",
    b"\"PowerShell\"",
    b"\"MultiEdit\"",
    b"\"REPL\"",
];

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
    eager: bool,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let event_name = super::payload_first(obj, "hook_event_name", hook)?;
    // For a tool hook: whether the call is over, and whether it failed.
    let (moment, phase) = match event_name {
        "SessionStart" => (Moment::SessionStart, None),
        "UserPromptSubmit" => (Moment::TurnStart, None),
        "PostToolBatch" => (Moment::BeforeModel, None),
        "PreToolUse" => (Moment::BeforeTool, Some(None)),
        "PostToolUse" => (Moment::AfterTool, Some(Some(false))),
        "PostToolUseFailure" => (Moment::AfterTool, Some(Some(true))),
        "SubagentStop" | "Stop" | "StopFailure" => (Moment::TurnEnd, None),
        "SessionEnd" => (Moment::SessionEnd, None),
        _ => return Ok(None),
    };
    let end = event_name == "SubagentStop";
    let subagent = super::agent_field(obj, end, opt_str, |actor| {
        if eager {
            super::lineage::claude(actor, payload);
        }
    })?;
    Ok(Some(HookEvent {
        host: host_name.into(),
        moment,
        hook_name: event_name.into(),
        session: opt_str(obj, "session_id")?,
        subagent,
        cwd: opt_str(obj, "cwd")?.map(PathBuf::from),
        tool: phase.map(|after| parse_tool(obj, after)).transpose()?,
        turn_end: (moment == Moment::TurnEnd)
            .then(|| parse_turn_end(obj, event_name))
            .transpose()?,
        raw: if eager { payload.clone() } else { Value::Null },
    }))
}

/// `after`: `None` before the call, else whether it failed.
fn parse_tool(obj: &Obj, after: Option<bool>) -> Result<Tool, String> {
    let name = super::tool_name(obj)?.to_string();
    let input = super::opt(obj, "tool_input", "a JSON object", Value::as_object)?;
    let field = |key| input.map_or(Ok(None), |input| opt_str(input, key));
    let file = |key| Ok::<_, String>(field(key)?.map(|p| vec![PathBuf::from(p)]));
    let writes = match name.as_str() {
        "Edit" | "Write" | "MultiEdit" => file("file_path")?,
        "NotebookEdit" => match file("notebook_path")? {
            Some(path) => Some(path),
            None => file("file_path")?,
        },
        _ if listed(READ_ONLY, &name) => Some(Vec::new()),
        _ => None,
    };
    // `Read` is the one built-in tool whose purpose is reading a whole file;
    // partial-range reads (`offset`/`limit`/`pages`) stay in `looks` only (S-12).
    let partial_read =
        input.is_some_and(|m| super::has_range_arg(m, &["offset", "limit", "pages"]));
    let reads = match name.as_str() {
        "Read" if !partial_read => file("file_path")?.unwrap_or_default(),
        _ => Vec::new(),
    };
    // Reading and searching tools: the file or directory they look in.
    let looks = match name.as_str() {
        "Read" | "NotebookRead" => match file("file_path")? {
            Some(path) => path,
            None => file("notebook_path")?.unwrap_or_default(),
        },
        "Grep" | "Glob" | "LS" => file("path")?.unwrap_or_default(),
        _ => Vec::new(),
    };
    let command = match listed(SHELL, &name) {
        true => field("command")?,
        false => None,
    };
    let input_bg = match input {
        Some(input) => opt_bool(input, "run_in_background")?.unwrap_or(false),
        None => false,
    };
    let response = obj.get("tool_response");
    let background = match after {
        None => input_bg || name == "Monitor",
        Some(true) => false,
        Some(false) => input_bg || name == "Monitor" || backgrounded(response),
    };
    let ok = match after {
        None => None,
        Some(true) => Some(false),
        Some(false) => post_tool_ok(&name, background, response),
    };
    Ok(Tool {
        name,
        id: opt_str(obj, "tool_use_id")?,
        writes,
        reads,
        looks,
        command,
        ok,
        background,
    })
}

fn parse_turn_end(obj: &Obj, event_name: &str) -> Result<TurnEnd, String> {
    let continued = opt_bool(obj, "stop_hook_active")?.unwrap_or(false);
    let background = match obj.get("background_tasks") {
        Some(Value::Array(tasks)) => Some(!tasks.is_empty()),
        None | Some(Value::Null) => None,
        Some(_) => return Err("background_tasks must be an array".into()),
    };
    let failed = event_name == "StopFailure"
        || obj.get("error").is_some_and(super::has_non_empty_value)
        || super::any_bool(obj, &["is_error", "interrupted", "aborted"]) == Some(true)
        || obj
            .get("stop_reason")
            .and_then(Value::as_str)
            .is_some_and(super::is_failed_stop_reason);
    let outcome = if failed {
        TurnOutcome::Failed
    } else {
        TurnOutcome::Normal
    };
    Ok(TurnEnd {
        outcome,
        background,
        can_continue: matches!(event_name, "Stop" | "SubagentStop"),
        continued,
    })
}

const SHELL: &str = "Bash PowerShell Monitor";

const READ_ONLY: &str = "
    Read NotebookRead Glob Grep LS WebFetch WebSearch LSP AskUserQuestion TodoRead TodoWrite
    TaskCreate TaskGet TaskList TaskUpdate TaskStop TaskOutput EnterPlanMode ExitPlanMode
    ToolSearch WaitForMcpServers ListMcpResourcesTool ReadMcpResourceTool ListAgents
    SendMessage CronCreate CronDelete CronList ScheduleWakeup PushNotification
    ReportFindings SendFeedback EndConversation ListPlugins ListSkills SearchPlugins
    SearchSkills SuggestPluginInstall SuggestSkills propose_skills Artifact SendUserFile
    ShareOnboardingGuide SubagentHandback RemoteTrigger";

/// Built-in tools besides the read-only and shell ones.
const BUILTIN: &str =
    "Edit Write MultiEdit NotebookEdit Agent Task Workflow REPL Skill EnterWorktree ExitWorktree";

fn is_builtin_tool(name: &str) -> bool {
    [READ_ONLY, SHELL, BUILTIN]
        .iter()
        .any(|list| listed(list, name))
}

fn backgrounded(response: Option<&Value>) -> bool {
    let Some(Value::Object(map)) = response else {
        return false;
    };
    let has_bg_task_id = match map.get("backgroundTaskId") {
        Some(Value::String(id)) => !id.is_empty(),
        Some(value) => !value.is_null(),
        None => false,
    };
    has_bg_task_id
        || map.get("backgroundedByUser") == Some(&Value::Bool(true))
        || map.get("timedOutAfterMs").is_some_and(|v| !v.is_null())
        || matches!(
            map.get("status").and_then(Value::as_str),
            Some("async_launched" | "remote_launched")
        )
}

fn post_tool_ok(name: &str, background: bool, response: Option<&Value>) -> Option<bool> {
    if background {
        return None;
    }
    let response = response.filter(|v| !v.is_null())?;
    if let Some(map) = response.as_object() {
        let yes = |key| map.get(key) == Some(&Value::Bool(true));
        if yes("interrupted") || yes("is_error") || yes("isError") {
            return Some(false);
        }
        if let Some(code) = exit_code(map) {
            return Some(code == 0);
        }
        if matches!(name, "Bash" | "PowerShell") {
            // Foreground Claude Code Bash/PowerShell responses omit `exit_code`;
            // PostToolUse runs on successful tool calls and carries `stdout` and
            // `interrupted: false`.
            let ran = map.get("stdout").is_some_and(Value::is_string)
                && map.get("interrupted") == Some(&Value::Bool(false));
            return ran.then_some(true);
        }
        return Some(true);
    }
    // Built-in tools return structured objects on success; a string
    // `tool_response` indicates a failed call delivered to a managed
    // PostToolUse hook. MCP tools may return plain strings on success.
    Some(!(response.is_string() && is_builtin_tool(name)))
}
