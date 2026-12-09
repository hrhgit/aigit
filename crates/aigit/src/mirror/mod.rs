//! Keeping the branch named by `aigit.main` level with `refs/aigit/main`.
pub(crate) mod align;
pub(crate) mod branch;

pub use align::align;
pub(crate) use branch::note_branch_moved;
pub use branch::state;
