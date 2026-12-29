//! Rust types shared by the base and native adapters. External programs
//! only need to implement the JSON protocol. Session ownership stays in the base.

mod event;
mod forward;
mod host;
mod wake;

// Normalized host-neutral event and fact data.
pub use event::{
    HookEvent, Lineage, Moment, ReadRange, Subagent, SubagentMoment, TaskState, Tool,
    TurnDisposition, TurnEnd, TurnOutcome,
};

// Forward hook input, replies and capabilities.
pub use forward::{CONTRACT_VERSION, HookInput, Reply, ReplyCapabilities, ShellAction};

// Reverse-wake contract.
pub use wake::{SteerOutcome, WakeCall, WakeCapabilities, WakeOutcome, WakeWitness};

// Native host adapter trait and rendering surface.
pub use host::{Host, HostCapabilities, Output, ToolHoldSpec};
