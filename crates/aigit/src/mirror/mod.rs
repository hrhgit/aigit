//! Mirroring between `refs/aigit/main` and the git branch named by `aigit.main`.
pub mod align;
pub mod branch;
mod intake;
pub mod state;

pub use align::{AlignResult, align, sync_seen_if_level};
pub(crate) use branch::{Advance, AdvanceOutcome, Checkout, Who, advance};
pub use state::{state, state_at};
