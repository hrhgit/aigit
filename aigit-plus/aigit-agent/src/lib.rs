//! Connects registered host adapters to aigit. See docs/plus/agent/README.md.

#[cfg(test)]
mod adapter_tests;

pub mod contract;
pub mod core;
pub use core::read_existing_token;
pub mod decide;
pub mod extension;
pub use extension::run_bundled_hook;
pub mod hosts;
pub(crate) mod platform;
pub mod usage;
mod wake_registry;
