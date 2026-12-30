//! Claude Code host adapter.
//!
//! Translates Claude Code hook payloads (`SessionStart`, `SessionEnd`,
//! `UserPromptSubmit`, `PostToolBatch`, `PreToolUse`, `PostToolUse`,
//! `PostToolUseFailure`, `SubagentStop`, `Stop`, `StopFailure`) to and from the
//! unified `aigit-agent` contract (`aigit_host_kit::contract`).

mod launch;
mod models;
mod quota;
mod recent;
mod stop_reason;
mod wake;
pub use wake::wake;
pub mod session_history;

use aigit_host_kit::contract::{
    HookEvent, Host, HostCapabilities, Moment, ReadRange, Reply, ShellAction, Tool, ToolHoldSpec,
    TurnEnd, WakeCall, WakeOutcome,
};
use aigit_host_kit::fields::{self, Obj, RawTurnEnd, exit_code, listed, object, opt_bool, opt_str};
use aigit_host_kit::files::read_json;
use aigit_host_kit::launch::{LaunchError, LaunchPlan, LaunchRequest};
use aigit_host_kit::models::ModelList;
use aigit_host_kit::quota::{Quota, TurnSelector, TurnStop};
use aigit_host_kit::recent::{MarkerMatch, Said};
use serde::Deserialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Claude;

fn config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| aigit_plugin_kit::platform::home_dir().map(|home| home.join(".claude")))
}

impl Host for Claude {
    fn session_env(&self) -> &'static [&'static str] {
        &["CLAUDE_CODE_SESSION_ID"]
    }

    fn can_launch(&self) -> bool {
        true
    }

    fn can_launch_unattended(&self) -> bool {
        true
    }

    fn launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        launch::launch(request)
    }

    fn can_read_recent(&self) -> bool {
        true
    }

    fn recent(&self, session: &str, last: usize) -> Result<Vec<Said>, LaunchError> {
        recent::read(session, last)
    }

    fn recent_marker(
        &self,
        session: &str,
        marker: &str,
        window: Option<aigit_host_kit::recent::MarkerWindow>,
    ) -> Result<MarkerMatch, LaunchError> {
        recent::find_marker(session, marker, window)
    }

    fn can_list_models(&self) -> bool {
        true
    }

    fn models(&self) -> Result<ModelList, LaunchError> {
        models::list()
    }

    fn can_quota(&self) -> bool {
        true
    }

    fn quota(&self, model: Option<&str>) -> Result<Quota, LaunchError> {
        quota::query(model)
    }

    fn can_stop_reason(&self) -> bool {
        true
    }

    fn stop_reason(&self, session: &str, selector: &TurnSelector) -> Result<TurnStop, LaunchError> {
        stop_reason::query(session, selector)
    }

    fn sessions(&self) -> Result<Value, String> {
        let config_dir = config_dir().ok_or("找不到 Claude Code 配置目录")?;
        let mut scopes = Vec::new();
        if let Some(extra) = std::env::var_os("AIGIT_SESSION_ROOTS") {
            scopes.extend(std::env::split_paths(&extra));
        }
        scopes.sort();
        scopes.dedup();
        let sessions = session_history::scan_scopes(&config_dir, &scopes)?;
        Ok(serde_json::json!({
            "version": aigit_host_kit::contract::CONTRACT_VERSION,
            "id": "claude",
            "sessions": sessions,
        }))
    }
    fn name(&self) -> &'static str {
        aigit_host_kit::Bundled::Claude.as_str()
    }

    fn parse_fields(
        &self,
        hook: Option<&str>,
        payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        parse_payload(self.name(), hook, payload)
    }

    fn resolve_lineage(&self, event: &HookEvent) -> Option<(Option<String>, bool)> {
        lookup_parent(event.subagent.as_ref()?.id.as_deref()?, &event.raw)
    }

    fn compiler_output<'a>(&self, event: &'a HookEvent) -> Option<&'a str> {
        event.raw["tool_response"]["stdout"]
            .as_str()
            .or_else(|| event.raw["error"].as_str())
    }

    fn wsl_path_fields(&self) -> &'static [&'static str] {
        &[
            "cwd",
            "transcript_path",
            "agent_transcript_path",
            "file_path",
            "filePath",
            "notebook_path",
            "path",
        ]
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        HOLD_SPEC
    }

    fn background_cwd_unknown(&self, event: &HookEvent) -> bool {
        match event.moment {
            // Claude supplies a hint, not the destination. Its wording is opaque.
            Moment::AfterTool => event.raw["tool_response"]["backgroundCwdHint"].is_string(),
            // Individual shell calls (or exec) already made their directory decisions.
            Moment::TurnEnd => event.raw["background_tasks"]
                .as_array()
                .is_some_and(|tasks| {
                    !tasks.is_empty() && tasks.iter().all(|task| task["type"] == "shell")
                }),
            _ => false,
        }
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: true,
            context_session_start: true,
            context_turn_start: true,
            context_before_tool: true,
            context_after_tool: true,
            ..HostCapabilities::default()
        }
    }

    fn shell_input<'a>(&self, event: &'a HookEvent) -> Option<(ShellAction, &'a str)> {
        if event.tool.as_ref()?.name != "Bash" {
            return None;
        }
        let input = &event.raw["tool_input"];
        fields::shell_input(event, input, &input["command"], ShellAction::Rewrite)
    }

    fn body(&self, event: &HookEvent, reply: &Reply) -> Option<Value> {
        if let Reply::Rewrite { command } = reply {
            let mut input = event.raw["tool_input"].clone();
            input["command"] = Value::String(command.clone());
            return Some(serde_json::json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse", "updatedInput": input
            }}));
        }
        let failure = event.hook_name == "PostToolUseFailure";
        fields::hook_output(&event.moment, reply, failure)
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

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        wake(call.session, call.address, call.text).into()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParentEvidence {
    parent_agent_id: Option<String>,
    spawn_depth: Option<u64>,
}

fn lookup_parent(id: &str, payload: &Value) -> Option<(Option<String>, bool)> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return None;
    }
    let session = payload["session_id"].as_str()?;
    let raw_path = payload["transcript_path"].as_str()?;
    let transcript = Path::new(raw_path);
    if !transcript.is_absolute()
        || !raw_path.ends_with(".jsonl")
        || session.trim() != session
        || matches!(session, "" | "." | "..")
        || session.contains(['/', '\\', ':', '\r', '\n', '\0'])
        || transcript.file_stem()?.to_str()? != session
    {
        return None;
    }
    let root = transcript.parent()?;
    let rel = format!("{session}/subagents/agent-{id}.meta.json");
    let meta: ParentEvidence = read_json(&root.join(&rel), false)?;
    // Depth one denotes a direct child of the root. A named parent on the
    // same record contradicts it. Unknown ancestry must not redirect notes.
    match meta.parent_agent_id.filter(|p| !p.is_empty()) {
        Some(parent)
            if parent != id
                && parent.trim() == parent
                && !parent.contains(['\r', '\n', '\0'])
                && meta.spawn_depth.is_none_or(|depth| depth > 1) =>
        {
            Some((Some(parent), false))
        }
        None if meta.spawn_depth == Some(1) => Some((None, true)),
        _ => None,
    }
}

/// Single-source `BeforeTool` hold table maintained right beside [`parse_tool`] (L-12).
const HOLD_SPEC: ToolHoldSpec = ToolHoldSpec {
    foreground_tools: &["Bash", "PowerShell", "MultiEdit", "REPL"],
    background_tools: &["Monitor"],
    background_bool_keys: &["run_in_background"],
    whole_file_write_tools: &["Write"],
};

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let body = fields::hook_field(obj.get("hook_event_name"), "hook_event_name")?;
    let event_name = fields::resolve_hook_name(hook, body, |a, b| a == b)?;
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
    let prompt = (moment == Moment::TurnStart)
        .then(|| fields::original_text(obj, "prompt"))
        .flatten()
        .filter(|text| {
            let text = text.trim();
            !(text.starts_with("<task-notification>") && text.ends_with("</task-notification>"))
        });
    let turn_end = (moment == Moment::TurnEnd)
        .then(|| parse_turn_end(obj, event_name))
        .transpose()?;
    let end = fields::is_subagent_end(&moment, turn_end.as_ref());
    let subagent = fields::agent_field(obj, event_name == "SubagentStop", end)?;
    Ok(Some(HookEvent {
        host: host_name.into(),
        moment,
        hook_name: event_name.into(),
        session: opt_str(obj, "session_id")?,
        subagent,
        cwd: opt_str(obj, "cwd")?.map(PathBuf::from),
        tool: phase.map(|after| parse_tool(obj, after)).transpose()?,
        prompt,
        turn_end,
        raw: Value::Null,
    }))
}

/// `after`: `None` before the call, else whether it failed.
fn parse_tool(obj: &Obj, after: Option<bool>) -> Result<Tool, String> {
    let name = fields::tool_name(obj)?.to_string();
    let input = fields::opt(obj, "tool_input", "a JSON object", Value::as_object)?;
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
    // `Read` is the one built-in tool whose purpose is reading a file;
    // partial-range reads stay out of `reads` (S-12) and record exact line ranges
    // in `read_ranges` unless `PostToolUse` `tool_response.file` confirms 1..=totalLines.
    let response = obj.get("tool_response");
    let (reads, read_ranges) = if name == "Read" {
        classify_claude_read(file("file_path")?, input, response, after == Some(false))
    } else {
        (Vec::new(), Vec::new())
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
    let whole_file_writes = if name == "Write" {
        writes.clone().unwrap_or_default()
    } else {
        Vec::new()
    };
    Ok(Tool {
        name,
        id: opt_str(obj, "tool_use_id")?,
        writes,
        whole_file_writes,
        reads,
        read_ranges,
        looks,
        command,
        ok,
        background: Some(background),
        task_id: None,
    })
}

fn classify_claude_read(
    paths: Option<Vec<PathBuf>>,
    input: Option<&Obj>,
    response: Option<&Value>,
    succeeded: bool,
) -> (Vec<PathBuf>, Vec<ReadRange>) {
    let Some(path) = paths.and_then(|mut v| v.pop()) else {
        return (Vec::new(), Vec::new());
    };
    let has_pages = input.is_some_and(|m| fields::has_range_arg(m, &["pages"]));
    if has_pages {
        return (Vec::new(), Vec::new());
    }
    if succeeded
        && let Some(f) = response
            .and_then(|v| v.get("file"))
            .and_then(Value::as_object)
        && let (Some(start), Some(num), Some(total)) = (
            f.get("startLine").and_then(Value::as_u64),
            f.get("numLines").and_then(Value::as_u64),
            f.get("totalLines").and_then(Value::as_u64),
        )
    {
        if start == 1 && total > 0 && num >= total {
            return (vec![path], Vec::new());
        }
        if let (Ok(s), Ok(n)) = (usize::try_from(start), usize::try_from(num))
            && s >= 1
            && n > 0
        {
            return (
                Vec::new(),
                vec![ReadRange {
                    path,
                    start: s,
                    end: s.saturating_add(n - 1),
                }],
            );
        }
        return (Vec::new(), Vec::new());
    }
    let has_range = input.is_some_and(|m| fields::has_range_arg(m, &["offset", "limit", "pages"]));
    if !has_range {
        (vec![path], Vec::new())
    } else if let Some((start, end)) = input.and_then(fields::range_from_args) {
        (Vec::new(), vec![ReadRange { path, start, end }])
    } else {
        (Vec::new(), Vec::new())
    }
}

fn parse_turn_end(obj: &Obj, event_name: &str) -> Result<TurnEnd, String> {
    let continued = opt_bool(obj, "stop_hook_active")?.unwrap_or(false);
    let background = match obj.get("background_tasks") {
        Some(Value::Array(tasks)) => Some(!tasks.is_empty()),
        None | Some(Value::Null) => None,
        Some(_) => return Err("background_tasks must be an array".into()),
    };
    let failed = event_name == "StopFailure"
        || obj.get("error").is_some_and(fields::has_non_empty_value)
        || fields::any_bool(obj, &["is_error", "interrupted", "aborted"]) == Some(true)
        || obj
            .get("stop_reason")
            .and_then(Value::as_str)
            .is_some_and(fields::is_failed_stop_reason);
    Ok(fields::build_turn_end(RawTurnEnd {
        failed,
        normal: true,
        background,
        can_continue: matches!(event_name, "Stop" | "SubagentStop"),
        continued,
        reply: fields::original_text(obj, "last_assistant_message"),
    }))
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
