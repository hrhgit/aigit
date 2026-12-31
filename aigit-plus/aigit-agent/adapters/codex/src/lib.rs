//! Codex CLI host adapter (verified against `codex-cli 0.173.0`).

mod activity;
mod app_server;
mod ended;
mod history;
mod launch;
mod lineage;
mod models;
mod quota;
mod recent;
mod stdio;
mod stop;
mod turn_launch;
mod wake;

use aigit_host_kit::contract::{
    HookEvent, Host, HostCapabilities, Moment, ReadRange, Reply, ShellAction, SteerOutcome, Tool,
    ToolHoldSpec, TurnEnd, WakeCall, WakeOutcome,
};
use aigit_host_kit::fields::{
    self, Obj, RawTurnEnd, any_bool, exit_code, listed, object, opt_str, trim_non_empty,
};
use aigit_host_kit::launch::{LaunchError, LaunchPlan, LaunchRequest};
use aigit_host_kit::models::ModelList;
use aigit_host_kit::quota::{Quota, TurnSelector, TurnStop};
use aigit_host_kit::recent::{MarkerMatch, Said};
use serde_json::Value;
use std::path::PathBuf;

pub use stdio::listed_hooks;

pub struct Codex;

const SHELL_TOOLS: &str = "Bash bash shell shell_command exec_command local_shell";

/// 非过渡代码：兼容 Codex 宿主发出的 Claude 风格编辑工具名（属外部宿主接口差异，非旧版 aigit 格式）。
const CLAUDE_COMPAT_EDIT_TOOLS: &str = "Edit Write MultiEdit NotebookEdit";

const READ_ONLY_TOOLS: &str = "read_file list_dir grep_files find_files view_image web_search
    update_plan request_user_input Read Grep Glob LS WebFetch WebSearch";

impl Host for Codex {
    fn name(&self) -> &'static str {
        aigit_host_kit::Bundled::Codex.as_str()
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

    fn can_select_launch_speed(&self) -> bool {
        true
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
        Ok(quota::read(model))
    }

    fn can_stop_reason(&self) -> bool {
        true
    }

    fn stop_reason(&self, session: &str, selector: &TurnSelector) -> Result<TurnStop, LaunchError> {
        Ok(stop::read(session, selector))
    }

    fn session_env(&self) -> &'static [&'static str] {
        &["CODEX_THREAD_ID"]
    }

    fn current_session(&self) -> Option<String> {
        history::current_session()
    }

    fn sessions(&self) -> Result<Value, String> {
        if std::env::var_os("AIGIT_SESSION_ACTIVITY").is_some() {
            return activity::read();
        }
        serde_json::to_value(history::response()?).map_err(|error| error.to_string())
    }

    fn parse_fields(
        &self,
        hook: Option<&str>,
        payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        parse_payload(self.name(), hook, payload)
    }

    fn resolve_lineage(&self, event: &HookEvent) -> Option<(Option<String>, bool)> {
        lineage::resolve(event)
    }

    fn can_tell_ended_tools(&self) -> bool {
        true
    }

    fn ended_tools(&self, event: &HookEvent, ids: &[String], since: u64) -> Vec<String> {
        lineage::own_transcript(event)
            .map(|path| ended::among(path, ids, since))
            .unwrap_or_default()
    }

    fn compiler_output<'a>(&self, event: &'a HookEvent) -> Option<&'a str> {
        let result = &event.raw["tool_response"];
        result["stdout"]
            .as_str()
            .or_else(|| result["output"].as_str())
            .or_else(|| result.as_str())
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        HOLD_SPEC
    }

    fn command_origin(&self, event: &HookEvent) -> Option<PathBuf> {
        event.tool.as_ref()?.command.as_ref()?;
        let target = event.cwd.as_deref()?;
        let origin = PathBuf::from(event.raw["cwd"].as_str()?);
        if origin != target {
            return Some(origin);
        }
        // With native Bash hooks, cwd names the command and the hook process
        // starts in the session. Only read the session header when they differ.
        if std::env::current_dir().ok()?.as_path() == target {
            return None;
        }
        let origin =
            history::session_dir(lineage::own_transcript(event)?, event.session.as_deref()?)?;
        (origin != target).then_some(origin)
    }

    /// Codex `hooks.json` omits `PreModelRequest` (`before_model: false`),
    /// so unidentified foreground holds are reclaimed on subsequent tool
    /// progress (scoped M-06), while identified async shell holds wait for
    /// their own completion, explicit idle, session end, or expiry.
    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: false,
            context_session_start: true,
            context_turn_start: true,
            context_before_tool: true,
            context_after_tool: true,
            ..HostCapabilities::default()
        }
    }

    fn shell_input<'a>(&self, event: &'a HookEvent) -> Option<(ShellAction, &'a str)> {
        let tool = event.tool.as_ref()?;
        if !listed(SHELL_TOOLS, &tool.name) || cfg!(windows) {
            return None;
        }
        let input = &event.raw["tool_input"];
        if let Some(shell) = input.get("shell") {
            let name = std::path::Path::new(shell.as_str()?)
                .file_name()?
                .to_str()?;
            if !matches!(name, "bash" | "sh" | "zsh") {
                return None;
            }
        }
        let command = match (input.get("command"), input.get("cmd")) {
            (Some(value), None) | (None, Some(value)) => value,
            (None, None) => input,
            _ => return None,
        };
        fields::shell_input(event, input, command, ShellAction::Retry)
    }

    fn body(&self, event: &HookEvent, reply: &Reply) -> Option<Value> {
        fields::hook_output(&event.moment, reply, false)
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

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        wake::wake(call)
    }

    fn queue(&self, call: &WakeCall) -> WakeOutcome {
        wake::queue(call)
    }

    fn can_steer(&self) -> bool {
        true
    }

    fn steer(&self, call: &WakeCall, turn: Option<&str>) -> SteerOutcome {
        app_server::steer(call, turn)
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
    background_bool_keys: &["run_in_background", "background"],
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
    let parsed_tool = matches!(moment, Moment::BeforeTool | Moment::AfterTool)
        .then(|| parse_tool(&moment, obj))
        .transpose()?;
    // Native Bash hooks report the launch directory as cwd. Some callers
    // forward the original exec_command input with a separate workdir.
    let mut cwd = opt_str(obj, "cwd")?.map(PathBuf::from);
    if parsed_tool
        .as_ref()
        .is_some_and(|tool| listed(SHELL_TOOLS, &tool.name))
        && let Some(workdir) = obj
            .get("tool_input")
            .and_then(|i| i.get("workdir"))
            .and_then(Value::as_str)
        && !workdir.is_empty()
    {
        let dir = PathBuf::from(workdir);
        if dir.is_absolute() {
            cwd = Some(dir);
        } else if let Some(base) = &mut cwd {
            base.push(dir);
        }
    }
    let prompt = (moment == Moment::TurnStart)
        .then(|| fields::original_text(obj, "prompt"))
        .flatten();
    let turn_end = (moment == Moment::TurnEnd)
        .then(|| parse_turn_end(obj, event_name))
        .transpose()?;
    let end = fields::is_subagent_end(&moment, turn_end.as_ref());
    let subagent = fields::agent_field(obj, event_name == "SubagentStop", end)?;
    Ok(Some(HookEvent {
        host: host_name.to_string(),
        moment,
        hook_name: event_name.into(),
        session: opt_str(obj, "session_id")?,
        subagent,
        cwd,
        tool: parsed_tool,
        prompt,
        turn_end,
        raw: Value::Null,
    }))
}

fn parse_tool(moment: &Moment, obj: &Obj) -> Result<Tool, String> {
    let name = fields::tool_name(obj)?.trim().to_string();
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
    let (reads, read_ranges) = read_paths(&name, input);
    let looks = look_paths(&name, input);
    let (ok, background) = if *moment == Moment::AfterTool {
        let raw_ok = parse_tool_ok(obj);
        if raw_ok == Some(false) {
            // A failed background tool launch did not leave work running (M-05).
            (Some(false), Some(false))
        } else {
            let bg = is_background_tool(moment, input, obj.get("tool_response"));
            ((!bg).then_some(raw_ok).flatten(), Some(bg))
        }
    } else {
        // Real Codex CLI reports `exec_command` as `Bash` without `yield_time_ms`
        // at `PreToolUse`, so a shell call without an explicit background flag may
        // transparently continue running and emit a late `PostToolUse` (even in a
        // later turn). Keep `background: None` (unknown) until completion/idle;
        // approval declines are indistinguishable from unpolled background work
        // without host end evidence.
        let bg = match explicit_background_flag(input) {
            Some(flag) => Some(flag),
            None if listed(SHELL_TOOLS, &name) => None,
            None => Some(false),
        };
        (None, bg)
    };
    let whole_file_writes = if name == "Write" {
        writes.clone().unwrap_or_default()
    } else if name == "apply_patch" {
        apply_patch_add_paths(input)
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
        background,
        task_id: None,
    })
}

/// The file a reading tool reads whole, or its concrete partial line range.
/// Indentation-mode and paged reads count as neither.
fn read_paths(name: &str, input: Option<&Value>) -> (Vec<PathBuf>, Vec<ReadRange>) {
    if !matches!(name, "read_file" | "Read") {
        return (Vec::new(), Vec::new());
    }
    let Some(obj) = input.and_then(Value::as_object) else {
        return (Vec::new(), Vec::new());
    };
    if obj.get("mode").and_then(Value::as_str) == Some("indentation")
        || fields::has_range_arg(obj, &["pages", "indentation"])
    {
        return (Vec::new(), Vec::new());
    }
    let Some(raw) = ["file_path", "path"]
        .iter()
        .find_map(|key| obj.get(*key).and_then(Value::as_str))
        .and_then(trim_non_empty)
    else {
        return (Vec::new(), Vec::new());
    };
    let path = PathBuf::from(raw);
    let has_range = fields::has_range_arg(
        obj,
        &["offset", "limit", "start_line", "end_line", "view_range"],
    );
    if !has_range {
        (vec![path], Vec::new())
    } else if let Some((start, end)) = fields::range_from_args(obj) {
        (Vec::new(), vec![ReadRange { path, start, end }])
    } else {
        (Vec::new(), Vec::new())
    }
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
        return trim_non_empty(s);
    }
    let obj = input.as_object()?;
    let from_command = match obj.get("command") {
        Some(Value::String(s)) => trim_non_empty(s),
        Some(Value::Array(arr)) => {
            let parts: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            let script = match parts[..] {
                [
                    "bash" | "sh" | "zsh" | "/bin/bash" | "/bin/sh",
                    "-c" | "-lc",
                    script,
                ] => trim_non_empty(script),
                _ => None,
            };
            let whole = parts.len() == arr.len() && !parts.is_empty();
            whole
                .then(|| script.or_else(|| trim_non_empty(&parts.join(" "))))
                .flatten()
        }
        _ => None,
    };
    from_command.or_else(|| {
        obj.get("cmd")
            .and_then(Value::as_str)
            .and_then(trim_non_empty)
    })
}

fn apply_patch_text(input: Option<&Value>) -> Option<&str> {
    let input = input?;
    input.as_str().or_else(|| {
        let obj = input.as_object()?;
        ["input", "patch", "command"]
            .iter()
            .find_map(|key| obj.get(*key).and_then(Value::as_str))
    })
}

fn apply_patch_paths(input: Option<&Value>) -> Option<Vec<PathBuf>> {
    fields::parse_apply_patch_paths(apply_patch_text(input)?)
}

fn apply_patch_add_paths(input: Option<&Value>) -> Vec<PathBuf> {
    apply_patch_text(input)
        .map(fields::parse_apply_patch_add_paths)
        .unwrap_or_default()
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
    if let Some(path) = trim_non_empty(raw).map(PathBuf::from)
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

fn explicit_background_flag(input: Option<&Value>) -> Option<bool> {
    let obj = input?.as_object()?;
    let mut saw_false = false;
    for key in ["run_in_background", "background"] {
        match obj.get(key).and_then(Value::as_bool) {
            Some(true) => return Some(true),
            Some(false) => saw_false = true,
            None => {}
        }
    }
    saw_false.then_some(false)
}

fn is_background_tool(moment: &Moment, input: Option<&Value>, response: Option<&Value>) -> bool {
    let yes = |obj: &Obj, key: &str| obj.get(key).and_then(Value::as_bool) == Some(true);
    if explicit_background_flag(input) == Some(true) {
        return true;
    }
    if *moment != Moment::AfterTool {
        return false;
    }
    let Some(resp) = response.and_then(Value::as_object) else {
        return false;
    };
    let task = ["backgroundTaskId", "background_task_id"]
        .iter()
        .find_map(|key| resp.get(*key).and_then(Value::as_str));
    if yes(resp, "background")
        || yes(resp, "running")
        || task.is_some_and(|s| trim_non_empty(s).is_some())
    {
        return true;
    }
    let present = |v: Option<&Value>| v.is_some_and(|v| !v.is_null());
    let has_exit_code = present(resp.get("exit_code"))
        || present(resp.get("metadata").and_then(|m| m.get("exit_code")));
    !has_exit_code && present(resp.get("process_id"))
}

fn parse_turn_end(obj: &Obj, event_name: &str) -> Result<TurnEnd, String> {
    let continued = fields::opt_bool(obj, "stop_hook_active")?.unwrap_or(false);
    // Whether one of the space-separated `keys` holds the boolean `value`.
    let any = |keys: &str, value: bool| {
        let mut keys = keys.split_whitespace();
        keys.any(|key| obj.get(key).and_then(Value::as_bool) == Some(value))
    };
    let error = obj.get("error").is_some_and(fields::has_non_empty_value);
    let failed = event_name == "Interrupt"
        || any("interrupted aborted is_error", true)
        || error
        || any("success", false)
        || obj
            .get("stop_reason")
            .or_else(|| obj.get("reason"))
            .and_then(Value::as_str)
            .is_some_and(fields::is_failed_stop_reason);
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
    // Both Stop and SubagentStop are Normal when not failed (matching Claude).
    Ok(fields::build_turn_end(RawTurnEnd {
        failed,
        normal: matches!(event_name, "Stop" | "SubagentStop"),
        background,
        can_continue: matches!(event_name, "Stop" | "SubagentStop"),
        continued,
        reply: fields::original_text(obj, "last_assistant_message"),
    }))
}

/// Runs the command planned by the Codex adapter for an unattended turn.
pub fn run_launch_turn() -> Result<(), LaunchError> {
    turn_launch::run()
}
