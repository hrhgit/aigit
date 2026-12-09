//! agy (Antigravity) host adapter.
//!
//! Translates Antigravity `hooks.json` lifecycle payloads (`SessionStart`,
//! `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) into [`HookEvent`]
//! values, and renders core [`Reply`] decisions back into Antigravity's
//! protojson stdout contract.

mod wake;

use super::{Obj, object, opt_bool, opt_str, opt_u64};
use crate::contract::{
    HookEvent, Host, Moment, Output, Reply, Tool, TurnEnd, TurnOutcome, WakeCall,
};
use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub struct Agy;

impl Host for Agy {
    fn name(&self) -> &'static str {
        "agy"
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
        super::lineage::agy(&mut actor, &event.raw)?;
        Some((actor.parent, actor.parent_is_root))
    }

    fn before_tool_needles(&self) -> &'static [&'static [u8]] {
        BEFORE_TOOL_NEEDLES
    }

    fn needs_foreground_hold(&self, tool: &Tool) -> bool {
        matches!(
            tool.name.as_str(),
            "run_command" | "multi_edit_file" | "multi_replace_file_content"
        )
    }

    fn context_at(&self) -> &'static [Moment] {
        &[Moment::SessionStart, Moment::BeforeModel]
    }

    fn body(&self, _event: &HookEvent, reply: &Reply) -> Option<Value> {
        match reply {
            Reply::Nothing => None,
            Reply::Context { text } => Some(json!({
                "injectSteps": [{"systemMessage": {"systemMessage": text}}]
            })),
            Reply::Continue { reason } => Some(json!({"decision": "continue", "reason": reason})),
        }
    }

    fn quiet(&self, event: &HookEvent) -> Output {
        noop_output(event.moment == Moment::BeforeTool)
    }

    fn noop(&self, hook: Option<&str>, payload: Option<&Value>) -> Output {
        // The installed command identifies the hook even when stdin is malformed.
        let name = hook
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| payload?.get("hookEventName")?.as_str().map(str::trim));
        noop_output(name == Some("PreToolUse"))
    }

    fn can_wake(&self) -> bool {
        true
    }

    fn wake_address(&self, event: &HookEvent) -> Option<String> {
        wake::wake_address(&event.raw)
    }

    fn wake(&self, call: &WakeCall) -> Result<(), String> {
        wake::wake(call.session, call.address, call.token, call.text)
    }
}

/// Byte needles in agy `PreToolUse` stdin that need parsing: background
/// launchers (`IsDaemon`, `schedule`, `invoke_subagent`, `swarm`, `run_workflow`)
/// and foreground-held shell / multi-file edit tools. Maintained right beside
/// [`parse_tool`] (M-05).
const BEFORE_TOOL_NEEDLES: &[&[u8]] = &[
    b"IsDaemon",
    b"\"schedule\"",
    b"\"invoke_subagent\"",
    b"\"swarm\"",
    b"\"run_workflow\"",
    b"\"run_command\"",
    b"\"multi_edit_file\"",
    b"\"multi_replace_file_content\"",
];

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
    eager: bool,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let body = super::hook_field(obj.get("hookEventName"), "hookEventName")?;
    let event_name = super::command_first(hook, body, |a, b| a == b)?;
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
    let subagent = match (session.as_deref(), root_session) {
        (Some(session_id), Some(root_id)) if session_id != root_id => {
            let end = moment == Moment::TurnEnd
                && obj.get("fullyIdle").and_then(Value::as_bool) == Some(true);
            let mut actor = super::lineage::actor(session_id.to_owned(), None, end);
            if eager {
                super::lineage::agy(&mut actor, payload);
            }
            Some(actor)
        }
        _ => None,
    };
    let cwd = parse_cwd(obj)?;
    let tool = matches!(moment, Moment::BeforeTool | Moment::AfterTool);
    Ok(Some(HookEvent {
        host: host_name.into(),
        moment,
        hook_name: event_name.into(),
        session,
        subagent,
        cwd,
        tool: tool
            .then(|| parse_tool(obj, moment == Moment::AfterTool))
            .transpose()?,
        turn_end: (moment == Moment::TurnEnd)
            .then(|| parse_turn_end(obj))
            .transpose()?,
        raw: if eager { payload.clone() } else { Value::Null },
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
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            let first = items
                .iter()
                .filter_map(Value::as_str)
                .find(|s| !s.is_empty());
            first.map(PathBuf::from)
        }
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
        "run_command" => match args.get("CommandLine").or_else(|| args.get("command")) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err("run_command CommandLine must be a string".into()),
        },
        _ => None,
    };
    let background = detect_background(&name, args, obj, after);
    Ok(Tool {
        id: opt_str(call, "id")?,
        writes: classify_tool_writes(&name, args),
        reads: read_paths(&name, args),
        looks: look_paths(&name, args),
        command,
        ok: after
            .then(|| determine_tool_ok(&name, obj, background))
            .flatten(),
        background,
        name,
    })
}

/// The file a reading tool reads whole. Outlines, code items, searches, and
/// partial-range reads (`StartLine`/`EndLine`/`ByteOffset`) do not count as
/// having read the file whole (S-12).
fn read_paths(name: &str, args: &Obj) -> Vec<PathBuf> {
    if !matches!(name, "read_file" | "view_file") {
        return Vec::new();
    }
    if super::has_range_arg(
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
    ) {
        return Vec::new();
    }
    let given = args.get("AbsolutePath").and_then(Value::as_str);
    given
        .filter(|s| !s.is_empty())
        .or_else(|| first_path_in_map(args))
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
        .find(|s| !s.is_empty())
}

fn detect_background(name: &str, args: &Obj, obj: &Obj, after: bool) -> bool {
    if after && (has_non_empty_error(obj) || result_exit_ok(obj) == Some(false)) {
        // A failed background tool launch did not leave work running (M-05).
        return false;
    }
    let from_call = match name {
        "run_command" => args.get("IsDaemon").and_then(Value::as_bool) == Some(true),
        "schedule" | "invoke_subagent" | "run_workflow" => true,
        "swarm" => args.get("action").and_then(Value::as_str) == Some("add"),
        _ => false,
    };
    if from_call || !after {
        return from_call;
    }
    match obj.get("result") {
        Some(Value::String(s)) if name == "run_command" => {
            header_exit_code(s).is_none()
                && result_header(s).any(|line| {
                    line.contains("running in the background") || line.contains("background task")
                })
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

fn determine_tool_ok(name: &str, obj: &Obj, background: bool) -> Option<bool> {
    if has_non_empty_error(obj) {
        return Some(false);
    }
    if name == "run_command" {
        return (!background).then(|| result_exit_ok(obj)).flatten();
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

fn has_non_empty_error(obj: &Obj) -> bool {
    obj.get("error").is_some_and(super::has_non_empty_value)
}

/// Lines in a `run_command` string result before the `Command output:` body.
fn result_header(s: &str) -> impl Iterator<Item = &str> {
    s.lines()
        .map(|line| line.trim_end_matches('\r'))
        .take_while(|line| !line.trim_start().starts_with("Command output:"))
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

fn parse_turn_end(obj: &Obj) -> Result<TurnEnd, String> {
    let continued = opt_bool(obj, "continuationActive")?.unwrap_or(false);
    let normal_reason = match obj.get("terminationReason") {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) if reason.is_empty() => None,
        Some(Value::String(reason)) => Some(reason == "NO_TOOL_CALL"),
        Some(_) => return Err("terminationReason must be a string".into()),
    };
    let fully_idle = opt_bool(obj, "fullyIdle")?;
    let outcome = if normal_reason == Some(false) || has_non_empty_error(obj) {
        TurnOutcome::Failed
    } else if normal_reason == Some(true) {
        TurnOutcome::Normal
    } else {
        TurnOutcome::Unknown
    };
    Ok(TurnEnd {
        outcome,
        background: fully_idle.map(|idle| !idle),
        can_continue: true,
        continued,
    })
}
