//! aigit-agent: connects coding agents (Claude Code, Codex, agy, dsh) to
//! aigit. The design is in docs/plus/agent/README.md.

pub mod contract;
pub mod core;
pub mod decide;
pub mod extension;
pub mod hosts;
pub(crate) mod platform;
pub mod usage;
mod wake_registry;
