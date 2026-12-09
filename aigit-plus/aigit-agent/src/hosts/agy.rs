//! agy (Antigravity) host adapter.
//!
//! Translates Antigravity `hooks.json` lifecycle payloads (`SessionStart`,
//! `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) into [`HookEvent`]
//! values, and renders core [`Reply`] decisions back into Antigravity's
//! protojson stdout contract.

mod bg;
mod wake;

use self::bg::{
    HOLD_SPEC, detect_background, determine_tool_ok, has_non_empty_error, parse_manage_task_update,
};
use super::{Obj, RawTurnEnd, object, opt_bool, opt_str, opt_u64, trim_non_empty};
use crate::contract::{
    HookEvent, Host, HostCapabilities, Moment, Output, Reply, Tool, ToolHoldSpec, TurnEnd, WakeCall,
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Agy;

impl Host for Agy {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn parse_fields(
        &self,
        hook: Option<&str>,
        payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        parse_payload(self.name(), hook, payload)
    }

    fn hook_field_keys(&self) -> &'static [&'static str] {
        &["hookEventName"]
    }

    fn resolve_lineage(&self, event: &HookEvent) -> Option<(Option<String>, bool)> {
        let mut actor = event.subagent.clone()?;
        super::lineage::agy(&mut actor, &event.raw)?;
        Some((actor.parent, actor.parent_is_root))
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        HOLD_SPEC
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: true,
            context_session_start: true,
            context_before_model: true,
            ..HostCapabilities::default()
        }
    }

    fn body(&self, _event: &HookEvent, reply: &Reply) -> Option<Value> {
        match super::non_empty_reply(reply) {
            Reply::Nothing => None,
            Reply::Context { text } => Some(json!({
                "injectSteps": [{"systemMessage": {"systemMessage": text}}]
            })),
            Reply::Continue { reason } => Some(json!({"decision": "continue", "reason": reason})),
        }
    }

    fn render_hook(&self, event: Option<&HookEvent>, hook: Option<&str>, reply: &Reply) -> Output {
        let reply = super::non_empty_reply(reply);
        if let Some(ev) = event
            && self.can_reply(ev, reply)
            && let Some(body) = self.body(ev, reply)
        {
            return Output::json(&body);
        }
        let is_pre_tool = event
            .map(|e| e.moment == Moment::BeforeTool)
            .unwrap_or_else(|| hook.map(str::trim) == Some("PreToolUse"));
        noop_output(is_pre_tool)
    }

    fn can_wake(&self) -> bool {
        true
    }

    fn wake_address(&self, event: &HookEvent) -> Option<String> {
        wake::wake_address(&event.raw)
    }

    fn wake_address_with_prev(&self, event: &HookEvent, prev: Option<&str>) -> Option<String> {
        wake::wake_address_with_prev(event, prev)
    }

    fn wake(&self, call: &WakeCall) -> Result<(), String> {
        wake::wake(call.session, call.address, call.token, call.text)
    }
}

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let body = super::hook_field(obj.get("hookEventName"), "hookEventName")?;
    let event_name = super::resolve_hook_name(hook, body, |a, b| a == b)?;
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
        opt_u64(obj, "invocationNum")?;
    }
    let session = opt_str(obj, "conversationId")?;
    let root_session = opt_str(obj, "rootConversationId")?;
    let cwd = parse_cwd(obj)?;
    let has_tool = matches!(moment, Moment::BeforeTool | Moment::AfterTool);
    let parsed_tool = has_tool
        .then(|| parse_tool(obj, moment == Moment::AfterTool))
        .transpose()?;
    // Translate `manage_task` `PostToolUse` directly into generic `Moment::TaskUpdate`.
    let moment = if moment == Moment::AfterTool
        && parsed_tool
            .as_ref()
            .is_some_and(|t| t.name == "manage_task")
        && let Some((task_id, state)) = parse_manage_task_update(obj)
    {
        Moment::TaskUpdate { task_id, state }
    } else {
        moment
    };
    let turn_end = (moment == Moment::TurnEnd)
        .then(|| parse_turn_end(obj))
        .transpose()?;
    let subagent = match (session.as_deref(), root_session) {
        (Some(session_id), Some(root_id)) if session_id != root_id => {
            let end = super::is_subagent_end(&moment, turn_end.as_ref());
            Some(super::lineage::actor(session_id.to_owned(), None, end))
        }
        _ => None,
    };
    Ok(Some(HookEvent {
        host: host_name.into(),
        moment,
        hook_name: event_name.into(),
        session,
        subagent,
        cwd,
        tool: parsed_tool,
        turn_end,
        raw: Value::Null,
    }))
}

/// Antigravity command hooks must write a JSON object on stdout and exit 0.
/// `PreToolUse` requires `"decision": "allow"` to let the call proceed under
/// the next hook or default permission policy without forcing an interactive
/// confirmation prompt (`"ask"`). Other lifecycle hooks take `{}` as no-op.
fn noop_output(before_tool: bool) -> Output {
    let allow = json!({ "decision": "allow" });
    Output::json(&if before_tool { allow } else { json!({}) })
}

fn parse_cwd(obj: &Obj) -> Result<Option<PathBuf>, String> {
    let direct = opt_str(obj, "cwd")?.map(PathBuf::from);
    let from_workspaces = match obj.get("workspacePaths") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
            .iter()
            .filter_map(Value::as_str)
            .find_map(trim_non_empty)
            .map(PathBuf::from),
        Some(Value::Array(_)) => return Err("workspacePaths entries must be strings".into()),
        Some(_) => return Err("workspacePaths must be an array of strings".into()),
    };
    Ok(direct.or(from_workspaces))
}

fn parse_tool(obj: &Obj, after: bool) -> Result<Tool, String> {
    let call = match obj.get("toolCall") {
        None => return Err("missing toolCall in tool hook payload".into()),
        Some(Value::Object(call)) => call,
        Some(_) => return Err("toolCall must be an object".into()),
    };
    let name = match call.get("name") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_owned(),
        _ => return Err("toolCall.name must be a non-empty string".into()),
    };
    let empty_args = Map::new();
    let args = match call.get("args") {
        None | Some(Value::Null) => &empty_args,
        Some(Value::Object(map)) => map,
        Some(_) => return Err("toolCall.args must be an object".into()),
    };
    let command = match name.as_str() {
        "run_command" => opt_str(args, "CommandLine")?.or(opt_str(args, "command")?),
        _ => None,
    };
    let background = detect_background(&name, args, obj, after);
    let task_id = match name.as_str() {
        "run_command" | "schedule" => {
            let conv = obj
                .get("conversationId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let step = obj.get("stepIdx").and_then(Value::as_u64);
            conv.zip(step).map(|(c, s)| format!("{c}/task-{s}"))
        }
        _ => None,
    };
    Ok(Tool {
        id: opt_str(call, "id")?,
        writes: classify_tool_writes(&name, args),
        reads: read_paths(&name, args, obj, after),
        looks: look_paths(&name, args),
        command,
        ok: after
            .then(|| determine_tool_ok(&name, obj, background))
            .flatten(),
        background,
        task_id,
        name,
    })
}

/// Classify an agy `read_file` / `view_file` `PostToolUse` string result header:
/// - `"Partial read..."` (byte-truncated) -> `Some(false)` (never a whole read)
/// - `"File is empty"` -> `Some(true)`
/// - `"Showing lines <start>-<end> of <total>"` -> `Some(start == 1 && end >= total && total > 0)`
/// - anything else (mock/empty) -> `None` (fall back to args).
fn classify_agy_read_result(result: &str) -> Option<bool> {
    let first = result.lines().next()?.trim();
    if first.starts_with("Partial read") {
        return Some(false);
    }
    if first == "File is empty" {
        return Some(true);
    }
    let rest = first.strip_prefix("Showing lines ")?;
    let (range, total_str) = rest.split_once(" of ")?;
    let (start_str, end_str) = range.split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    let total: u64 = total_str.trim().parse().ok()?;
    Some(start == 1 && end >= total && total > 0)
}

/// The file a reading tool reads whole. Outlines, code items, searches, and
/// partial-range reads (`StartLine`/`EndLine`/`ByteOffset`) do not count as
/// having read the file whole (S-12), unless `PostToolUse.result` explicitly
/// shows the entire file (`Showing lines 1-N of N` / `File is empty`); a
/// byte-truncated `Partial read` never counts as a whole read.
fn read_paths(name: &str, args: &Obj, obj: &Obj, after: bool) -> Vec<PathBuf> {
    if !matches!(name, "read_file" | "view_file") {
        return Vec::new();
    }
    let whole_from_result = if after {
        obj.get("result")
            .and_then(Value::as_str)
            .and_then(classify_agy_read_result)
    } else {
        None
    };
    let is_whole = match whole_from_result {
        Some(whole) => whole,
        None => !super::has_range_arg(
            args,
            &[
                "StartLine",
                "EndLine",
                "ByteOffset",
                "start_line",
                "end_line",
                "byte_offset",
                "offset",
                "limit",
            ],
        ),
    };
    if !is_whole {
        return Vec::new();
    }
    let given = args.get("AbsolutePath").and_then(Value::as_str);
    given
        .and_then(trim_non_empty)
        .or_else(|| first_path_in_map(args).map(str::to_string))
        .map(|s| vec![PathBuf::from(s)])
        .unwrap_or_default()
}

/// The file or directory a reading, listing or searching tool looks in.
fn look_paths(name: &str, args: &Obj) -> Vec<PathBuf> {
    let keys: &[&str] = match name {
        "read_file" | "view_file" | "view_file_outline" => &["AbsolutePath", "File"],
        "view_code_item" => &["File", "AbsolutePath"],
        "list_dir" => &["DirectoryPath"],
        "find_by_name" => &["SearchDirectory"],
        "grep_search" | "code_search" => &["SearchPath", "SearchDirectory"],
        _ => return Vec::new(),
    };
    let given = keys
        .iter()
        .filter_map(|key| args.get(*key).and_then(Value::as_str))
        .find(|s| !s.is_empty())
        .or_else(|| first_path_in_map(args));
    given.map(|s| vec![PathBuf::from(s)]).unwrap_or_default()
}

const WRITE_TOOLS: &str = "edit_file write_file write_to_file multi_edit_file
    replace_file_content multi_replace_file_content delete_file";

const READ_ONLY_TOOLS: &str = "read_file view_file view_file_outline view_code_item list_dir
    find_by_name grep_search code_search search_web read_url_content list_resources
    read_resource ask_question update_steps update_focus define_subagent schedule
    read_board post_message swarm_wait search_marketplace list_plugin_accounts";

fn classify_tool_writes(name: &str, args: &Obj) -> Option<Vec<PathBuf>> {
    if super::listed(WRITE_TOOLS, name) {
        // Known file-modifying tool without an extractable path: return None
        // so the core falls back to a full workspace scan instead of assuming
        // zero files were modified.
        let paths = write_paths(name, args);
        return (!paths.is_empty()).then_some(paths);
    }
    let action = args.get("Action").and_then(Value::as_str);
    let read_only = super::listed(READ_ONLY_TOOLS, name)
        || (name == "manage_task" && matches!(action, Some("list" | "status")))
        || (name == "manage_subagents" && action == Some("list"));
    read_only.then(Vec::new)
}

fn write_paths(name: &str, args: &Obj) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut found = vec![first_path_in_map(args)];
    if name == "multi_edit_file" {
        for key in ["Edits", "edits"] {
            let items = args
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            found.extend(items.filter_map(|item| item.as_object().map(first_path_in_map)));
        }
    }
    for path in found.into_iter().flatten().map(PathBuf::from) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn first_path_in_map(map: &Obj) -> Option<&str> {
    ["Path", "TargetFile", "file_path", "path"]
        .iter()
        .filter_map(|key| map.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
}

fn parse_turn_end(obj: &Obj) -> Result<TurnEnd, String> {
    let continued = opt_bool(obj, "continuationActive")?.unwrap_or(false);
    let normal_reason = opt_str(obj, "terminationReason")?.map(|r| r == "NO_TOOL_CALL");
    let fully_idle = opt_bool(obj, "fullyIdle")?;
    Ok(super::build_turn_end(RawTurnEnd {
        failed: normal_reason == Some(false) || has_non_empty_error(obj),
        normal: normal_reason == Some(true),
        background: fully_idle.map(|idle| !idle),
        can_continue: true,
        continued,
    }))
}
