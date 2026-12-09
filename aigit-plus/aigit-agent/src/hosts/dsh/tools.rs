use super::{Obj, opt_bool, opt_str};
use crate::contract::{ReadRange, Tool, ToolHoldSpec};
use serde_json::Value;
use std::path::PathBuf;

/// Single-source `BeforeTool` hold table maintained right beside [`parse_tool`] (S-08, L-12).
/// `subagent*` is only treated as background when explicitly launched in background
/// (`run_in_background: true` or `AfterTool` `kind == "activation"`).
pub(super) const HOLD_SPEC: ToolHoldSpec = ToolHoldSpec {
    foreground_tools: &["bash", "pwsh", "terminal_send", "run_code", "apply_patch"],
    background_tools: &[],
    background_bool_keys: &["run_in_background"],
    whole_file_write_tools: &["write"],
};

pub(super) fn parse_tool(obj: &Obj, after: bool) -> Result<Tool, String> {
    let name = opt_str(obj, "tool_name")?
        .or(opt_str(obj, "name")?)
        .ok_or_else(|| "missing tool_name".to_string())?;
    let id = opt_str(obj, "call_id")?.or(opt_str(obj, "tool_call_id")?);
    let args = match obj.get("tool_input").or_else(|| obj.get("arguments")) {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => return Err("tool_input must be a JSON object".into()),
    };
    let writes = classify_writes(&name, args)?;
    let (reads, read_ranges) = read_paths(&name, args)?;
    let looks = look_paths(&name, args)?;
    let command = match (name.as_str(), args) {
        ("bash" | "pwsh", Some(args)) => opt_str(args, "command")?,
        ("terminal_send", Some(args)) if opt_bool(args, "submit")? != Some(false) => {
            opt_str(args, "text")?
        }
        _ => None,
    };
    // S-08: `subagent*` is marked background ONLY when explicitly launched in background
    // (`run_in_background: true` at `BeforeTool`, or `value.kind == "activation" | "background" | "promoted"`
    // at `AfterTool`); synchronous subagent completions must not stick a 7200s bg hold.
    let explicit_bg = args.map_or(Ok(None), |a| opt_bool(a, "run_in_background"))? == Some(true);
    let (ok, background) = match after {
        true => classify_after_tool(&name, explicit_bg, obj)?,
        false => (None, explicit_bg),
    };
    let whole_file_writes = if name == "write" {
        writes.clone().unwrap_or_default()
    } else if name == "apply_patch" {
        match args {
            Some(args) => path(args, ["input", "patch"])?
                .as_deref()
                .map(super::super::parse_apply_patch_add_paths)
                .unwrap_or_default(),
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };
    Ok(Tool {
        name,
        id,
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

/// The first of `keys` given as a path.
fn path(args: &Obj, keys: [&str; 2]) -> Result<Option<String>, String> {
    Ok(opt_str(args, keys[0])?.or(opt_str(args, keys[1])?))
}

/// The file a reading tool targets: `read`, and `str_replace_editor` with
/// `command: view` (used by `look_paths`, including partial-range reads).
fn read_target_paths(tool_name: &str, args: Option<&Obj>) -> Result<Vec<PathBuf>, String> {
    let Some(args) = args else {
        return Ok(Vec::new());
    };
    let reading = match tool_name {
        "read" => true,
        "str_replace_editor" => opt_str(args, "command")?.as_deref() == Some("view"),
        _ => false,
    };
    if !reading {
        return Ok(Vec::new());
    }
    let found = path(args, ["file_path", "path"])?;
    Ok(found.map(|p| vec![PathBuf::from(p)]).unwrap_or_default())
}

/// The file a reading tool reads whole, or its concrete partial line range;
/// paged reads stay in `look_paths` only (S-12).
fn read_paths(
    tool_name: &str,
    args: Option<&Obj>,
) -> Result<(Vec<PathBuf>, Vec<ReadRange>), String> {
    let targets = read_target_paths(tool_name, args)?;
    let Some(path) = targets.into_iter().next() else {
        return Ok((Vec::new(), Vec::new()));
    };
    if args.is_some_and(|a| super::super::has_range_arg(a, &["pages"])) {
        return Ok((Vec::new(), Vec::new()));
    }
    let has_range = args.is_some_and(|a| {
        super::super::has_range_arg(
            a,
            &["offset", "limit", "view_range", "start_line", "end_line"],
        )
    });
    if !has_range {
        Ok((vec![path], Vec::new()))
    } else if let Some((start, end)) = args.and_then(super::super::range_from_args) {
        Ok((Vec::new(), vec![ReadRange { path, start, end }]))
    } else {
        Ok((Vec::new(), Vec::new()))
    }
}

/// The file or directory a reading or searching tool looks in: what it
/// reads (including partial ranges), and `glob` and `grep` (`path`).
fn look_paths(tool_name: &str, args: Option<&Obj>) -> Result<Vec<PathBuf>, String> {
    match (tool_name, args) {
        ("glob" | "grep", Some(args)) => Ok(path(args, ["path", "file_path"])?
            .map(PathBuf::from)
            .into_iter()
            .collect()),
        _ => read_target_paths(tool_name, args),
    }
}

fn classify_writes(tool_name: &str, args: Option<&Obj>) -> Result<Option<Vec<PathBuf>>, String> {
    let one = |p: Option<String>| p.map(|p| vec![PathBuf::from(p)]);
    let args = match (tool_name, args) {
        (name, _) if super::super::listed(NON_WRITING, name) => return Ok(Some(vec![])),
        ("write" | "edit" | "str_replace_editor" | "apply_patch", Some(args)) => args,
        _ => return Ok(None),
    };
    Ok(match tool_name {
        "write" | "edit" => one(path(args, ["file_path", "path"])?),
        "apply_patch" => path(args, ["input", "patch"])?
            .as_deref()
            .and_then(super::super::parse_apply_patch_paths),
        _ => match opt_str(args, "command")?.as_deref() {
            Some("view") => Some(vec![]),
            Some("create" | "str_replace" | "insert") => one(path(args, ["path", "file_path"])?),
            _ => None,
        },
    })
}

/// Tools shipped in `dsh` (`@deepseek-ai/dsh-tool-*`) that never write workspace files.
const NON_WRITING: &str = "read read_image glob grep working_directory todo_write
    ask_user_question present skill web_search web_fetch job_output job_list job_kill
    terminal_read terminal_list get_goal create_goal update_goal schedule_create
    schedule_list schedule_view schedule_edit session_search session_event_search
    session_trace session_event_trace session_event_read cordis_inspect_list
    cordis_inspect_query load_workspace_dependencies list_agents list_subagent_models
    team_task_create team_task_list team_task_get team_task_update";

fn classify_after_tool(
    tool_name: &str,
    requested_bg: bool,
    obj: &Obj,
) -> Result<(Option<bool>, bool), String> {
    let result_obj = match obj.get("tool_result").or_else(|| obj.get("result")) {
        None | Some(Value::Null) => {
            return Ok(match opt_bool(obj, "is_error")? {
                Some(is_err) => (Some(!is_err), !is_err && requested_bg),
                None => (None, requested_bg),
            });
        }
        Some(Value::Object(map)) => map,
        Some(_) => return Err("tool_result must be a JSON object".into()),
    };
    let is_error = opt_bool(result_obj, "is_error")?
        .or(opt_bool(result_obj, "isError")?)
        .or(opt_bool(obj, "is_error")?);
    if is_error == Some(true) {
        return Ok((Some(false), false));
    }
    let detail = result_obj
        .get("value")
        .filter(|v| !v.is_null())
        .or_else(|| result_obj.get("meta").filter(|v| !v.is_null()));
    if let Some(Value::Object(val)) = detail {
        let flag = |v: &Obj, key: &str| v.get(key).and_then(Value::as_bool).unwrap_or(false);
        match val.get("kind").and_then(Value::as_str) {
            Some("activation") => return Ok((Some(true), true)),
            Some("background" | "promoted") => return Ok((None, true)),
            Some("foreground") if val.contains_key("exitCode") => {
                let exit_ok = val.get("exitCode").and_then(Value::as_i64) == Some(0);
                let stopped = val.get("stopped").is_some_and(|v| !v.is_null());
                let sandbox = val.get("sandbox").and_then(Value::as_object);
                let sandbox_bad =
                    sandbox.is_some_and(|s| flag(s, "denied") || flag(s, "runnerFailed"));
                let clean = exit_ok
                    && !flag(val, "timedOut")
                    && !flag(val, "aborted")
                    && !stopped
                    && !sandbox_bad;
                return Ok((Some(clean), false));
            }
            Some("foreground") => {
                if val.contains_key("waitReason")
                    && let Some(status) = val.get("sessionStatus").and_then(Value::as_object)
                    && status.get("kind").and_then(Value::as_str) == Some("exited")
                {
                    let clean = status.get("exitCode").and_then(Value::as_i64) == Some(0)
                        && status.get("signal").is_none_or(Value::is_null);
                    return Ok((Some(clean), false));
                }
                return Ok((None, false));
            }
            _ => {}
        }
        if val.get("phase").and_then(Value::as_str) == Some("commit") {
            let all_completed = val
                .get("operations")
                .and_then(Value::as_array)
                .is_none_or(|ops| {
                    ops.iter()
                        .all(|op| op.get("status").and_then(Value::as_str) == Some("completed"))
                });
            return Ok((Some(!flag(val, "cancelled") && all_completed), false));
        }
    }
    if matches!(tool_name, "bash" | "pwsh") {
        let status_text = detail
            .and_then(Value::as_str)
            .or_else(|| result_obj.get("status_tail").and_then(Value::as_str));
        if let Some(text) = status_text {
            return Ok((persistent_shell_ok(text), false));
        }
        if is_error == Some(false) && !requested_bg && detail.is_none() {
            return Ok((None, false));
        }
    }
    Ok(match is_error {
        Some(false) => (Some(true), requested_bg),
        Some(true) => (Some(false), false),
        None => (None, requested_bg),
    })
}

/// Persistent `bash`/`pwsh` (`@deepseek-ai/dsh-tool-bash-persistent`,
/// `@deepseek-ai/dsh-tool-pwsh-persistent`) returns a string with a trailing
/// exit status marker instead of a structured `{ kind, exitCode }` object.
fn persistent_shell_ok(text: &str) -> Option<bool> {
    let marker = text.trim_end().lines().last()?;
    if marker == "[Command timed out or OOM]" || marker.starts_with("[shell killed by signal:") {
        return Some(false);
    }
    let code = marker
        .strip_prefix("[Command finished with exit code ")
        .or_else(|| marker.strip_prefix("[shell exited: code "))?;
    Some(code.strip_suffix(']')?.parse::<i32>().ok()? == 0)
}
