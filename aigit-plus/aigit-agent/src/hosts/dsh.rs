//! DeepSeek Harness (`dsh`) adapter.
//!
//! `dsh` exposes in-process Cordis events (`agent/created`, `agent/pre-step`,
//! `tools/pre-execute`, `tools/post-execute`, `agent/turn-stopping`, and
//! `session/event`, `session/disposed`). The companion bundle in `hosts/dsh/`
//! forwards each moment as JSON on stdin to `aigit-agent hook dsh <hook>` and
//! applies the JSON action printed on stdout.

use super::{Obj, object, opt_bool, opt_str, opt_u64};
use crate::contract::{
    HookEvent, Host, Moment, Reply, Subagent, SubagentMoment, Tool, TurnEnd, TurnOutcome, WakeCall,
};
use serde_json::{Value, json};
use std::path::PathBuf;

mod tools;
mod wake;
use tools::{BEFORE_TOOL_NEEDLES, needs_foreground_hold, parse_tool};

pub struct Dsh;

impl Host for Dsh {
    fn name(&self) -> &'static str {
        "dsh"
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

    fn before_tool_needles(&self) -> &'static [&'static [u8]] {
        BEFORE_TOOL_NEEDLES
    }

    fn needs_foreground_hold(&self, tool: &Tool) -> bool {
        needs_foreground_hold(tool)
    }

    fn context_at(&self) -> &'static [Moment] {
        &[
            Moment::SessionStart,
            Moment::TurnStart,
            Moment::BeforeModel,
            Moment::BeforeTool,
            Moment::AfterTool,
        ]
    }

    fn body(&self, _event: &HookEvent, reply: &Reply) -> Option<Value> {
        match reply {
            Reply::Nothing => None,
            Reply::Context { text } => Some(json!({"action": "context", "text": text})),
            Reply::Continue { reason } => Some(json!({"action": "continue", "reason": reason})),
        }
    }

    fn can_wake(&self) -> bool {
        true
    }

    /// The bridge hands the words over only while the agent is idle.
    fn wake_checks_idle(&self) -> bool {
        true
    }

    fn wake_address(&self, event: &HookEvent) -> Option<String> {
        wake::wake_address(event)
    }

    fn wake(&self, call: &WakeCall) -> Result<(), String> {
        wake::wake(call.session, call.address, call.text)
    }
}

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
    clone_raw: bool,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let body = super::hook_field(obj.get("hook").or_else(|| obj.get("event")), "hook")?;
    let hook_name = super::command_first(hook, body, |a, b| family(a) == family(b))?;
    let Some(moment) = resolve_moment(hook_name, obj)? else {
        return Ok(None);
    };
    let session = opt_str(obj, "session_id")?.or(opt_str(obj, "session")?);
    let turn_end = (moment == Moment::TurnEnd)
        .then(|| parse_turn_end(obj, hook_name))
        .transpose()?;
    let subagent = match obj.get("subagent") {
        None | Some(Value::Null) => None,
        Some(Value::Object(actor)) => {
            let id = opt_str(actor, "id")?;
            let kind = opt_str(actor, "kind")?;
            // A subagent pausing with active background jobs/subagents is not
            // finished yet (M-07).
            let end = moment == Moment::TurnEnd
                && turn_end.as_ref().is_none_or(|t| t.background != Some(true));
            if end && id.is_none() {
                return Err("subagent end requires id".into());
            }
            let raw_parent = opt_str(actor, "parent")?;
            let parent_is_root = opt_bool(actor, "parent_is_root")?.unwrap_or(false);
            Some(Subagent {
                id,
                kind,
                parent: (!parent_is_root).then_some(raw_parent).flatten(),
                parent_is_root,
                moment: end.then_some(SubagentMoment::End),
            })
        }
        Some(_) => return Err("subagent must be an object".into()),
    };
    let tool = matches!(moment, Moment::BeforeTool | Moment::AfterTool);
    Ok(Some(HookEvent {
        host: host_name.to_string(),
        moment,
        hook_name: hook_name.into(),
        session,
        subagent,
        cwd: opt_str(obj, "cwd")?.map(PathBuf::from),
        tool: tool
            .then(|| parse_tool(obj, moment == Moment::AfterTool))
            .transpose()?,
        turn_end,
        raw: if clone_raw {
            payload.clone()
        } else {
            Value::Null
        },
    }))
}

/// The names that mean the same hook: the bundle's own and dsh's events.
fn family(name: &str) -> &str {
    match name {
        "session-start" | "agent/created" | "compaction/end" => "session-start",
        "session-end" | "session/disposed" => "session-end",
        "agent/pre-step" => "pre-step",
        "before-tool" | "tools/pre-execute" => "before-tool",
        "after-tool" | "tools/post-execute" => "after-tool",
        "turn-end" | "agent/turn-stopping" | "turn/end" | "subagent/end" => "turn-end",
        other => other,
    }
}

fn resolve_moment(hook_name: &str, obj: &Obj) -> Result<Option<Moment>, String> {
    let step = || -> Result<Option<u64>, String> {
        match opt_u64(obj, "step").map_err(|_| "step must be a positive integer")? {
            Some(0) => Err("step must be >= 1".into()),
            step => Ok(step),
        }
    };
    let moment = match family(hook_name) {
        "session-start" if hook_name == "compaction/end" => {
            if obj.get("error").is_some_and(|v| !v.is_null()) {
                return Ok(None);
            }
            Moment::SessionStart
        }
        "session-start" => Moment::SessionStart,
        "session-end" => Moment::SessionEnd,
        "turn-start" => match step()? {
            Some(step) if step != 1 => {
                return Err(format!("turn-start expects step 1, got {step}"));
            }
            _ => Moment::TurnStart,
        },
        "before-model" => match step()? {
            Some(step) if step < 2 => {
                return Err(format!("before-model expects step >= 2, got {step}"));
            }
            _ => Moment::BeforeModel,
        },
        "pre-step" if hook_name == "agent/pre-step" => match step()? {
            None | Some(1) => Moment::TurnStart,
            Some(_) => Moment::BeforeModel,
        },
        "before-tool" => Moment::BeforeTool,
        "after-tool" => Moment::AfterTool,
        "turn-end" => Moment::TurnEnd,
        _ => return Ok(None),
    };
    Ok(Some(moment))
}

fn parse_turn_end(obj: &Obj, hook_name: &str) -> Result<TurnEnd, String> {
    let continued = opt_bool(obj, "continued")?.unwrap_or(false);
    let aborted = opt_bool(obj, "aborted")?;
    let has_bg = opt_bool(obj, "has_background_work")?;
    let active_jobs = opt_u64(obj, "active_jobs")?;
    let active_subagents = opt_u64(obj, "active_subagents")?;
    let reason_settled = match obj.get("stop_reason").or_else(|| obj.get("reason")) {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) => stop_reason_settled(reason),
        Some(Value::Object(map)) => {
            let kind = map
                .get("kind")
                .and_then(Value::as_str)
                .ok_or_else(|| "stop_reason.kind must be a string".to_string())?;
            stop_reason_settled(kind)
        }
        Some(_) => return Err("stop_reason must be a string or JSON object".into()),
    };
    let has_error = obj.get("error").is_some_and(super::has_non_empty_value);
    let bg_active = has_bg == Some(true)
        || active_jobs.is_some_and(|count| count > 0)
        || active_subagents.is_some_and(|count| count > 0);
    let background = if bg_active {
        Some(true)
    } else if active_jobs == Some(0) && active_subagents == Some(0) {
        Some(false)
    } else {
        None
    };
    let outcome = if reason_settled == Some(false) || aborted == Some(true) || has_error {
        TurnOutcome::Failed
    } else if reason_settled == Some(true) {
        TurnOutcome::Normal
    } else {
        TurnOutcome::Unknown
    };
    let can_continue = match obj.get("dsh_event").and_then(Value::as_str) {
        Some("agent/turn-stopping") => true,
        Some("turn/end" | "subagent/end") => false,
        _ => {
            hook_name == "agent/turn-stopping"
                || obj.get("hook").and_then(Value::as_str) == Some("agent/turn-stopping")
        }
    };
    Ok(TurnEnd {
        outcome,
        background,
        can_continue,
        continued,
    })
}

fn stop_reason_settled(reason: &str) -> Option<bool> {
    if reason == "completed" {
        Some(true)
    } else if super::is_failed_stop_reason(reason) {
        Some(false)
    } else {
        None
    }
}
