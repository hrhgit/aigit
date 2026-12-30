//! Reverse-wake contract between the host-agnostic core and host wake adapters.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Wake-address witness extracted from a hook event without expensive I/O.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeWitness {
    /// No wake address observed on this call; preserve any stored address.
    #[default]
    Keep,
    /// Explicit opaque wake address witnessed by this hook.
    Address { address: String },
    /// Stateful or deferred wake address (e.g. cached port discovery).
    Deferred {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
    },
}

/// Reverse-wake capabilities declared independently of hook parsing/rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WakeCapabilities {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub can_wake: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub checks_idle: bool,
}

/// Outcome of asking a host to wake an idle session from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeOutcome {
    /// The host confirmed it accepted the wake message.
    Delivered,
    /// Definite failure before delivery or explicit refusal by the host: safe
    /// to keep the todos undelivered and retry later.
    Failed(String),
    /// No proof of delivery. Retain for the next normal hook but do not
    /// issue another automatic wake for these same notes.
    Unconfirmed(String),
}

/// Confirm both the interrupted turn and the new turn receiving the text.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SteerOutcome {
    Delivered {
        interrupted: String,
        turn: String,
    },
    Failed {
        error: String,
        message: String,
    },
    Uncertain {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<String>,
    },
}

impl SteerOutcome {
    pub fn failed(error: &str, message: impl Into<String>) -> Self {
        Self::Failed {
            error: error.to_owned(),
            message: message.into(),
        }
    }
}

impl From<Result<(), String>> for WakeOutcome {
    fn from(res: Result<(), String>) -> Self {
        match res {
            Ok(()) => Self::Delivered,
            Err(why) => Self::Failed(why),
        }
    }
}

/// What a host gets when asked to wake an idle session (docs/plus/agent/wake.md).
#[derive(Debug, Clone, Copy)]
pub struct WakeCall<'a> {
    /// The main agent's session id, as the host's hooks reported it.
    pub session: &'a str,
    /// The working directory the session runs in.
    pub dir: &'a Path,
    /// What `Host::wake_address` last returned for this session, if anything.
    pub address: Option<&'a str>,
    /// The words to hand over, the same text turn end would give.
    pub text: &'a str,
}
