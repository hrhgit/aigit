//! Forward hook exchange contract: normalized input, replies, capabilities, and lazy resolvers.

use super::event::{HookEvent, Lineage};
use super::wake::{HostBinding, WakeWitness};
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
    /// At the end of a turn: do not end it; go on with `reason`.
    Continue { reason: String },
}

impl Reply {
    /// Treat whitespace-only `Context`, `Deny`, or `Continue` as `Nothing`.
    pub(super) fn non_empty(&self) -> &Self {
        match self {
            Self::Context { text } if text.trim().is_empty() => &Self::Nothing,
            Self::Deny { reason } if reason.trim().is_empty() => &Self::Nothing,
            Self::Continue { reason } if reason.trim().is_empty() => &Self::Nothing,
            other => other,
        }
    }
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
    #[serde(default)]
    pub wake_witness: WakeWitness,
}

/// Lazy lookups invoked by the core ONLY when directory state proves an
/// expensive host query is needed (always called outside the directory lock).
pub trait HookResolvers {
    /// Trusted selection made by the base, never deserialized from an event.
    fn binding(&self) -> Option<&HostBinding> {
        None
    }

    fn can_resolve_lineage(&self) -> bool {
        false
    }

    fn resolve_lineage(&self) -> Option<Lineage> {
        None
    }

    /// `None` is a successful lookup with an unknown parent. A transport
    /// failure must not register an unknown parent and suppress later lookups.
    fn try_resolve_lineage(&self) -> Result<Option<Lineage>, String> {
        Ok(self.resolve_lineage())
    }

    fn needs_wake_resolve(&self, _prev: Option<&str>) -> bool {
        false
    }

    fn resolve_wake_address(&self, _prev: Option<&str>) -> Option<String> {
        None
    }

    /// Like `try_resolve_lineage`, distinguish no new evidence from a broken exchange.
    fn try_resolve_wake_address(&self, prev: Option<&str>) -> Result<Option<String>, String> {
        Ok(self.resolve_wake_address(prev))
    }
}

/// Zero-cost resolver for adapters with no deferred lookups.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoResolvers;

impl HookResolvers for NoResolvers {}
