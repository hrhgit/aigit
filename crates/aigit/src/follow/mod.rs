//! Repository-wide work-directory traversal (`spread`), walk progress
//! (`spread_seen` and transient `BusyLock` probing), and multi-round walk
//! coordination under `spread.lock`.
//!
//! Single-directory follow rules live in [`crate::workdir`] and
//! [`crate::mirror`]; this module coordinates walking across connected
//! directories without holding `runner.lock`.
mod progress;
mod spread;
mod walk;

pub(crate) use progress::{BusyLock, LOCK, WalkNeed, reset_seen, walk_need};
pub(crate) use walk::Walker;
