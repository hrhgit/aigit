//! Mirroring between `refs/aigit/main` and the git branch named by `aigit.main`.
pub mod align;
pub mod branch;
mod intake;
pub mod state;

pub(crate) use align::follow_main_checkout;
pub use align::{AlignMode, AlignResult, align, align_prepare_opts, needs_align, wait_aligned};
pub(crate) use branch::{Advance, AdvanceOutcome, Checkout, Who, advance};
pub use state::state_at;
