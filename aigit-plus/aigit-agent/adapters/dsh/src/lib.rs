//! DeepSeek Harness (`dsh`) adapter.
//!
//! `dsh` exposes in-process Cordis events (`agent/created`, `agent/pre-step`,
//! `tools/pre-execute`, `tools/post-execute`, `agent/turn-stopping`, and
//! `session/event`, `session/disposed`). The companion bundle in `hosts/dsh/`
//! forwards each event as JSON on stdin to `aigit-agent-dsh hook <event>` and
//! applies the JSON action printed on stdout.

use aigit_host_kit::contract::{
    HookEvent, Host, HostCapabilities, Moment, Reply, ShellAction, Subagent, SubagentMoment,
    ToolHoldSpec, TurnEnd, WakeCall, WakeOutcome,
};
use aigit_host_kit::fields::{self, Obj, RawTurnEnd, object, opt_bool, opt_str, opt_u64};
use aigit_host_kit::launch::{LaunchError, LaunchPlan, LaunchRequest};
use aigit_host_kit::models::ModelList;
use aigit_host_kit::recent::{MarkerMatch, Said};
use serde_json::{Value, json};
use std::path::PathBuf;

pub mod launch;
mod metadata;
mod models;
mod recent;
mod sessions;
mod tools;
mod wake;
use tools::{HOLD_SPEC, parse_tool};

pub struct Dsh;

impl Host for Dsh {
    fn session_env(&self) -> &'static [&'static str] {
        &["DSH_SESSION_ID"]
    }

    fn can_launch(&self) -> bool {
        true
    }

    fn can_launch_unattended(&self) -> bool {
        true
    }

    fn launch(&self, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
        launch::plan(request)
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

    fn sessions(&self) -> std::result::Result<Value, String> {
        sessions::response()
    }

    fn root_session(&self, event: &HookEvent) -> Option<String> {
        let child = event.subagent.as_ref()?;
        if !child.parent_is_root {
            return None;
        }
        // Only emit when root_session is well-formed and distinct from child id.
        let root = event.raw["subagent"]["root_session"].as_str()?;
        valid_root_session(root, child.id.as_deref(), event.session.as_deref())
            .then(|| root.to_owned())
    }

    fn name(&self) -> &'static str {
        aigit_host_kit::Bundled::Dsh.as_str()
    }

    fn parse_fields(
        &self,
        hook: Option<&str>,
        payload: &Value,
    ) -> Result<Option<HookEvent>, String> {
        parse_payload(self.name(), hook, payload)
    }

    fn hook_field_keys(&self) -> &'static [&'static str] {
        &["hook", "event"]
    }

    fn same_hook_name(&self, cli: &str, payload: &str) -> bool {
        family(cli) == family(payload)
    }

    fn is_before_tool_hook(&self, hook_name: &str) -> bool {
        family(hook_name) == "before-tool"
    }

    fn can_resolve_lineage(&self) -> bool {
        false
    }

    fn session_source(&self, event: &HookEvent) -> Option<String> {
        if event.moment != Moment::SessionStart {
            return None;
        }
        event
            .session_source()
            .map(str::to_string)
            .or_else(|| (event.hook_name == "compaction/end").then(|| "compact".to_string()))
    }

    fn before_tool_spec(&self) -> ToolHoldSpec {
        HOLD_SPEC
    }

    fn render_matchers(&self, matchers: &mut Value) -> String {
        metadata::render(matchers)
    }

    fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            before_model: true,
            context_session_start: true,
            context_turn_start: true,
            context_before_model: true,
            context_before_tool: true,
            context_after_tool: true,
            ..HostCapabilities::default()
        }
    }

    fn shell_input<'a>(&self, event: &'a HookEvent) -> Option<(ShellAction, &'a str)> {
        if event.tool.as_ref()?.name != "bash" {
            return None;
        }
        let input = &event.raw["tool_input"];
        fields::shell_input(event, input, &input["command"], ShellAction::Retry)
    }

    fn body(&self, _event: &HookEvent, reply: &Reply) -> Option<Value> {
        match reply.non_empty() {
            Reply::Nothing | Reply::Rewrite { .. } => None,
            Reply::Context { text } => Some(json!({"action": "context", "text": text})),
            Reply::Deny { reason } => Some(json!({"action": "deny", "reason": reason})),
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

    fn wake(&self, call: &WakeCall) -> WakeOutcome {
        wake::wake(call.session, call.address, call.text)
    }
}

fn parse_payload(
    host_name: &str,
    hook: Option<&str>,
    payload: &Value,
) -> Result<Option<HookEvent>, String> {
    let obj = object(payload)?;
    let body = fields::hook_field(obj.get("hook").or_else(|| obj.get("event")), "hook")?;
    let hook_name = fields::resolve_hook_name(hook, body, |a, b| family(a) == family(b))?;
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
            // Single four-host subagent-end rule: end unless active background work.
            let end = fields::is_subagent_end(&moment, turn_end.as_ref());
            if end && id.is_none() {
                return Err("subagent end requires id".into());
            }
            let raw_parent = opt_str(actor, "parent")?;
            let mut parent_is_root = opt_bool(actor, "parent_is_root")?.unwrap_or(false);
            let mut parent = (!parent_is_root).then_some(raw_parent.clone()).flatten();
            if let Some(root) = actor.get("root_session").filter(|v| !v.is_null()) {
                let valid = root.as_str().is_some_and(|r| {
                    parent_is_root
                        && raw_parent.is_none()
                        && valid_root_session(r, id.as_deref(), session.as_deref())
                });
                if !valid {
                    // Degrade inconsistent root_session to unknown lineage rather
                    // than failing the hook and dropping version publishing.
                    parent_is_root = false;
                    parent = None;
                }
            }
            Some(Subagent {
                id,
                kind,
                parent,
                parent_is_root,
                moment: end.then_some(SubagentMoment::End),
            })
        }
        Some(_) => return Err("subagent must be an object".into()),
    };
    let parsed_tool = matches!(moment, Moment::BeforeTool | Moment::AfterTool)
        .then(|| parse_tool(obj, moment == Moment::AfterTool))
        .transpose()?;
    Ok(Some(HookEvent {
        host: host_name.to_string(),
        moment,
        hook_name: hook_name.into(),
        session,
        subagent,
        cwd: opt_str(obj, "cwd")?.map(PathBuf::from),
        tool: parsed_tool,
        prompt: None,
        turn_end,
        raw: Value::Null,
    }))
}

/// Whether a `dsh` subagent's `root_session` is well-formed and consistent.
fn valid_root_session(root: &str, child_id: Option<&str>, session: Option<&str>) -> bool {
    !root.trim().is_empty()
        && root.trim() == root
        && !root.contains(['\0', '\n', '\r'])
        && child_id.is_some_and(|child| root != child)
        && session.is_none_or(|sid| Some(sid) == child_id)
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
    let has_error = obj.get("error").is_some_and(fields::has_non_empty_value);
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
    let can_continue = match obj.get("dsh_event").and_then(Value::as_str) {
        Some("agent/turn-stopping") => true,
        Some("turn/end" | "subagent/end") => false,
        _ => {
            hook_name == "agent/turn-stopping"
                || obj.get("hook").and_then(Value::as_str) == Some("agent/turn-stopping")
        }
    };
    Ok(fields::build_turn_end(RawTurnEnd {
        failed: reason_settled == Some(false) || aborted == Some(true) || has_error,
        normal: reason_settled == Some(true),
        background,
        can_continue,
        continued,
        reply: None,
    }))
}

fn stop_reason_settled(reason: &str) -> Option<bool> {
    if reason == "completed" {
        Some(true)
    } else if fields::is_failed_stop_reason(reason) {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_host_kit::contract::{Host, Moment, Reply, WakeWitness};

    #[test]
    fn normalized_hook_input_uses_host_wire_v1_and_carries_wake_witness() {
        let payload = json!({
            "hook": "agent/created",
            "session_id": "session-1",
            "cwd": "/tmp/project",
            "aigit_wake": { "port": 43123, "token": "abc123" }
        });
        let event = Dsh
            .parse_owned(None, payload)
            .expect("parse hook")
            .expect("recognized hook");
        assert_eq!(event.moment, Moment::SessionStart);

        let value = serde_json::to_value(Dsh.normalize(&event)).expect("serialize host-wire v1");
        assert_eq!(value["version"], 1);
        assert_eq!(value["event"]["host"], "dsh");
        assert_eq!(value["event"]["session"], "session-1");
        assert_eq!(value["wake_witness"]["kind"], "address");
        let WakeWitness::Address { address } = Dsh.wake_witness(&event) else {
            panic!("expected wake address witness");
        };
        assert_eq!(address, r#"{"port":43123,"token":"abc123"}"#);
    }

    #[test]
    fn hook_replies_render_host_bridge_actions() {
        let event = HookEvent {
            host: "dsh".into(),
            moment: Moment::BeforeTool,
            hook_name: "before-tool".into(),
            session: Some("session-1".into()),
            subagent: None,
            cwd: None,
            tool: None,
            prompt: None,
            turn_end: None,
            raw: Value::Null,
        };
        assert_eq!(
            Dsh.body(
                &event,
                &Reply::Deny {
                    reason: "read the file first".into(),
                },
            ),
            Some(json!({"action":"deny", "reason":"read the file first"}))
        );
        assert_eq!(
            Dsh.body(
                &event,
                &Reply::Context {
                    text: "follow-up context".into(),
                },
            ),
            Some(json!({"action":"context", "text":"follow-up context"}))
        );
    }
}
