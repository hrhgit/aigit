//! Message delivery: note storage and completion rules (`note`), premise
//! validity (`premise`), write receipts (`receipt`), shared
//! selection/identity helpers (`select`), and narrow role-oriented internal
//! entry points:
//! - [`hook`]: per-hook delivery (`say`, `say_read`, `say_visitor`, `deliver_notes`)
//! - [`turn`]: turn-end handover and next-turn deferral
//! - [`wake`]: lock-free stirred refresh and wake todo leasing/settlement
//! - [`refresh`]: snapshot refresh and `publish-failed` settlement checks

pub(in crate::core) mod access;
pub(in crate::core) mod hook;
pub mod note;
pub mod premise;
pub mod receipt;
pub(in crate::core) mod refresh;
mod select;
pub(in crate::core) mod turn;
pub(in crate::core) mod wake;

#[cfg(test)]
mod selection_tests;

#[cfg(test)]
mod deliver_tests;

#[cfg(test)]
mod protocol_tests;
