//! Keeping the branch named by `aigit.main` level with `refs/aigit/main`.
pub(crate) mod align;
pub(crate) mod branch;

pub use align::align;
pub use branch::state;
pub(crate) use branch::{BranchMove, move_branch_ref, sync_branch_seen_recovery};
