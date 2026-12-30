//! Forward hook exchange contract: normalized input, replies and capabilities.

use super::event::HookEvent;
use super::wake::WakeWitness;
use serde::{Deserialize, Serialize};

/// Schema version for normalized [`HookInput`] passed across the adapter/core boundary.
pub const CONTRACT_VERSION: u32 = 1;

fn default_contract_version() -> u32 {
    CONTRACT_VERSION
}

/// What the core wants said back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    /// Say nothing; the host goes on as usual.
    Nothing,
    /// Text the agent reads now: next to a tool's result, or at the start
    /// of a session, a turn or a model call.
    Context { text: String },
    /// Before a tool runs: refuse the call and show `reason` as an error.
    Deny { reason: String },
    /// Replace only the shell source. Permission decisions stay with the host.
    Rewrite { command: String },
    /// At the end of a turn: do not end it; go on with `reason`.
    Continue { reason: String },
}

impl Reply {
    /// Treat whitespace-only replies as nothing.
    pub fn non_empty(&self) -> &Self {
        match self {
            Self::Context { text } if text.trim().is_empty() => &Self::Nothing,
            Self::Deny { reason } if reason.trim().is_empty() => &Self::Nothing,
            Self::Rewrite { command } if command.trim().is_empty() => &Self::Nothing,
            Self::Continue { reason } if reason.trim().is_empty() => &Self::Nothing,
            other => other,
        }
    }
}

/// Opt-in for exact shell source on an individual before-tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellAction {
    Rewrite,
    Retry,
}

/// Reply variants this specific hook invocation can return to its host.
/// `Reply::Nothing` is always valid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReplyCapabilities {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub context: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deny: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellAction>,
    #[serde(rename = "continue", skip_serializing_if = "std::ops::Not::not")]
    pub continue_turn: bool,
}

impl ReplyCapabilities {
    /// Whether this invocation can carry `reply` back to the host.
    pub fn allows(&self, reply: &Reply) -> bool {
        match reply {
            Reply::Nothing => true,
            Reply::Context { .. } => self.context,
            Reply::Deny { .. } => self.deny,
            Reply::Rewrite { .. } => self.shell == Some(ShellAction::Rewrite),
            Reply::Continue { .. } => self.continue_turn,
        }
    }
}

/// Normalized, host-neutral facts and per-call capabilities consumed by the core.
/// Native `raw` payloads stay inside the host adapter (`event.raw == Value::Null`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookInput {
    #[serde(default = "default_contract_version")]
    pub version: u32,
    pub event: HookEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_source: Option<String>,
    #[serde(default)]
    pub replies: ReplyCapabilities,
    #[serde(default)]
    pub before_model: bool,
    #[serde(default)]
    pub foreground_hold: bool,
    /// Background activity without evidence that it uses the reported cwd.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub background_cwd_unknown: bool,
    /// Session directory when a shell hook reports a different launch cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_origin: Option<std::path::PathBuf>,
    #[serde(default)]
    pub wake_witness: WakeWitness,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<aigit_diagnostics_kit::Diagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_cargo_packages: Vec<String>,
}
