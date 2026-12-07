//! The contract between the host adapters and the core of aigit-agent.
//!
//! Every host (Claude Code, Codex, agy, dsh) runs
//! `aigit-agent hook <host> [<hook>]` with its own hook payload on stdin.
//! The host's adapter turns the payload into a `HookEvent`, the core decides
//! a `Reply`, and the adapter turns the reply into what the host expects on
//! stdout, plus the exit code.
//!
//! This is the shared interface for every adapter. Host-specific behavior
//! belongs in the corresponding file under `hosts/`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// When the host called us.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Moment {
    /// A session starts, resumes, or starts again after compaction.
    SessionStart,
    /// A host session has been disposed or is shutting down.
    SessionEnd,
    /// Someone starts a turn (the user's prompt).
    TurnStart,
    /// Inside a turn, right before the model is asked again
    /// (agy's PreInvocation).
    BeforeModel,
    /// A tool is about to run.
    BeforeTool,
    /// A tool has run.
    AfterTool,
    /// The host says the turn is over.
    TurnEnd,
}

/// One call from a host, in the same shape for every host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookEvent {
    /// "claude", "codex", "agy" or "dsh".
    pub host: String,
    pub moment: Moment,
    /// Resolved hook name, including when the host only supplies it via argv.
    #[serde(default)]
    pub hook_name: String,
    /// The host's id for the session (session id, thread id,
    /// conversation id).
    pub session: Option<String>,
    /// Present when a child agent, rather than the top-level agent, caused
    /// this hook. Hosts that do not identify the caller leave this unknown.
    pub subagent: Option<Subagent>,
    /// The directory the session works in.
    pub cwd: Option<PathBuf>,
    /// For `BeforeTool` and `AfterTool`.
    pub tool: Option<Tool>,
    /// For `TurnEnd`.
    pub turn_end: Option<TurnEnd>,
    /// The payload as the host sent it.
    pub raw: Value,
}

impl HookEvent {
    /// Host-provided start reason (such as startup, resume or compact).
    pub fn session_source(&self) -> Option<&str> {
        (self.moment == Moment::SessionStart)
            .then(|| self.raw.get("source")?.as_str())
            .flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagent {
    /// The host's id for this child agent, when available.
    pub id: Option<String>,
    /// The host's role or agent type, when available.
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    /// The host's name for the tool.
    pub name: String,
    /// The host's id for this call, when it has one.
    pub id: Option<String>,
    /// Files this call writes, creates, deletes or moves (both ends of a
    /// move), as the host gave them: absolute, or relative to `cwd`.
    /// `None` when the adapter cannot tell (shell commands, tools it does
    /// not know). `Some(vec![])` for a tool known not to write files.
    pub writes: Option<Vec<PathBuf>>,
    /// The command line, for shell-like tools.
    pub command: Option<String>,
    /// After the call: did it succeed? `None` when the host does not say.
    pub ok: Option<bool>,
    /// The call goes on running in the background after it returns.
    pub background: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnEnd {
    /// Whether the turn is fully settled. `Some(true)` means the host confirms
    /// no work remains and the turn was not interrupted or failed.
    /// `Some(false)` means the host has evidence of an error, interruption, or
    /// active background work. `None` means the host lacks enough information.
    /// Serde represents these states as JSON `true`, `false`, and `null`.
    pub settled: Option<bool>,
    /// The specific hook can keep this turn active by returning Continue.
    /// Some hosts report failed or post-hoc endings at the same moment.
    #[serde(default)]
    pub can_continue: bool,
    /// This turn was itself kept going by a `Reply::Continue` (Claude's
    /// `stop_hook_active`, agy's `continuationActive`).
    pub continued: bool,
}

/// What the core wants said back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    /// Say nothing; the host goes on as usual.
    Nothing,
    /// Before a tool: do not run it this time. The agent reads `reason`.
    Deny { reason: String },
    /// Text the agent reads now: next to a tool's result, or at the start
    /// of a session, a turn or a model call.
    Context { text: String },
    /// At the end of a turn: do not end it; go on with `reason`.
    Continue { reason: String },
}

/// What the adapter prints and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl Output {
    /// Nothing on stdout, exit 0: the host goes on as usual.
    pub fn quiet() -> Output {
        Output {
            stdout: String::new(),
            stderr: String::new(),
            code: 0,
        }
    }
}

/// One host's adapter.
pub trait Host {
    /// "claude", "codex", "agy" or "dsh".
    fn name(&self) -> &'static str;

    /// Turn the host's payload into an event. `hook` is the hook name given
    /// on the command line, for hosts whose payload does not carry it.
    /// `Ok(None)`: a hook this adapter does not use.
    fn parse(&self, hook: Option<&str>, payload: &Value) -> Result<Option<HookEvent>, String>;

    /// Can this particular hook call carry this reply? When it cannot, the
    /// core keeps the message for a later moment.
    fn can_reply(&self, event: &HookEvent, reply: &Reply) -> bool;

    /// Host-specific no-op output for malformed or unused hook calls.
    /// Hosts that accept empty output can use the default implementation.
    fn noop(&self, _hook: Option<&str>, _payload: Option<&Value>) -> Output {
        Output::quiet()
    }

    /// What to print, and the exit code, for `reply` to `event`.
    fn render(&self, event: &HookEvent, reply: &Reply) -> Output;
}

#[cfg(test)]
mod tests {
    use super::TurnEnd;
    use serde_json::json;

    #[test]
    fn settled_serializes_as_true_false_or_null() {
        for (settled, expected) in [
            (Some(true), json!(true)),
            (Some(false), json!(false)),
            (None, json!(null)),
        ] {
            let turn_end = TurnEnd {
                settled,
                can_continue: false,
                continued: false,
            };
            let encoded = serde_json::to_value(turn_end).unwrap();
            assert_eq!(encoded["settled"], expected);
        }

        let missing_field: TurnEnd = serde_json::from_value(json!({
            "can_continue": false,
            "continued": false
        }))
        .unwrap();
        assert_eq!(missing_field.settled, None);
    }
}
