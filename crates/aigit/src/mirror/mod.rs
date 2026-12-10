//! Mirroring between `refs/aigit/main` and the git branch named by `aigit.main`.
pub mod align;
pub mod branch;
mod intake;
pub mod state;

pub use align::{AlignMode, AlignResult, align, align_prepare};
pub(crate) use branch::{Advance, AdvanceOutcome, Checkout, Who, advance};
pub use state::state_at;
