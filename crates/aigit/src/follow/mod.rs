//! Per-directory consumers of the Git main ref. Only worktree locks authorize writes.
mod db;
mod progress;
mod scheduler;
mod spread;
mod walk;

pub(crate) use progress::BusyLock;
pub(crate) use scheduler::{WalkNeed, connected, walk_need};
pub(crate) use walk::FollowRun;

pub(crate) const WORKERS: usize = 4;
