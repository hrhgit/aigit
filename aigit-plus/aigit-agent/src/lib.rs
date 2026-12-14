//! Connects registered host adapters to aigit. See docs/plus/agent/README.md.

#[cfg(test)]
mod adapter_tests;

pub mod contract;
pub mod core;
pub mod decide;
pub mod extension;
pub mod hosts;
pub(crate) mod platform;
pub mod usage;
mod wake_registry;
