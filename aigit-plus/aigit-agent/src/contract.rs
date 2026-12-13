//! The contract between host adapters and the core of `aigit-agent`.
//!
//! Layers (strictly acyclic):
//! - `event`: normalized, host-neutral facts (`HookEvent`, `Moment`, `Tool`,
//!   `TurnEnd`, `Subagent`, `Lineage`).
//! - `wake`: reverse-wake contract and base-owned session binding
//!   (`WakeWitness`, `WakeCapabilities`, `HostBinding`, `WakeCall`,
//!   `WakeOutcome`, `WakeAdapter`, `WakeRegistry`).
//! - `forward`: forward hook exchange shared by built-in and external adapters
//!   (`CONTRACT_VERSION`, `HookInput`, `Reply`, `ReplyCapabilities`,
//!   `HookResolvers`, `NoResolvers`).
//! - `host`: built-in in-process `Host` adapter trait, native rendering
//!   surface (`Output`, `HostCapabilities`, `ToolHoldSpec`), and crate-internal
//!   bridges (`HostHookResolvers`, `HostWakeAdapter`).
//!
//! Host-specific behavior belongs in `hosts/` (built-in) or external host
//! executables speaking the `v1` protocol via `extension/`.

mod event;
mod forward;
mod host;
mod wake;

#[cfg(test)]
mod tests;

// Normalized host-neutral event and fact data.
pub use event::{
    HookEvent, Lineage, Moment, ReadRange, Subagent, SubagentMoment, TaskState, Tool,
    TurnDisposition, TurnEnd, TurnOutcome,
};

// Forward hook input, replies, capabilities, and lazy resolvers.
pub use forward::{
    CONTRACT_VERSION, HookInput, HookResolvers, NoResolvers, Reply, ReplyCapabilities,
};

// Reverse-wake contract and base-owned session binding.
pub use wake::{
    HostBinding, WakeAdapter, WakeCall, WakeCapabilities, WakeOutcome, WakeRegistry, WakeWitness,
};

// Built-in in-process host adapter trait and rendering surface.
pub use host::{Host, HostCapabilities, Output, ToolHoldSpec};

// Crate-internal bridges between native `Host` adapters and the host-agnostic core.
pub(crate) use host::{HostHookResolvers, HostWakeAdapter};
