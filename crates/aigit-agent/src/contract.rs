//! The contract between the host adapters and the core of aigit-agent.
//!
//! Every host (Claude Code, Codex, agy, dsh) runs
//! `aigit-agent hook <host> [<hook>]` with its own hook payload on stdin.
//! The host's adapter turns the payload into a `HookEvent`, the core decides
//! a `Reply`, and the adapter turns the reply into what the host expects on
//! stdout, plus the exit code.
//!
//! This file is the same on every adapter's branch. Adapters do not change
//! it: a change an adapter needs is written down in its notes
//! (`crates/aigit-agent/notes/<host>.md`).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// When the host called us.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Moment {
    /// A session starts, resumes, or starts again after compaction.
    SessionStart,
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
    /// The host's id for the session (session id, thread id,
    /// conversation id).
    pub session: Option<String>,
    /// The directory the session works in.
    pub cwd: Option<PathBuf>,
    /// For `BeforeTool` and `AfterTool`.
    pub tool: Option<Tool>,
    /// For `TurnEnd`.
    pub turn_end: Option<TurnEnd>,
    /// The payload as the host sent it.
    pub raw: Value,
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
    /// The turn really ended: nothing still running in the background, not
    /// cut short by an error or by the user.
    pub settled: bool,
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

    /// Can the host carry this kind of reply at this moment? When it cannot,
    /// the core keeps the message for a later moment.
    fn can_reply(&self, moment: Moment, reply: &Reply) -> bool;

    /// What to print, and the exit code, for `reply` to `event`.
    fn render(&self, event: &HookEvent, reply: &Reply) -> Output;
}
