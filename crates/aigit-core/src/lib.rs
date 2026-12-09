//! aigit kernel: a library that operates on one data directory (`<git-common-dir>/aigit`).
//!
//! It does four things: record versions with their base, detect conflicts,
//! queue and atomically land candidates, and ask a hook before landing.
mod advance;
mod conflict;
pub mod dropped;
pub mod error;
pub mod events;
pub mod git;
pub mod hook;
mod inside;
mod landing;
mod merges;
mod message;
mod migrate;
pub mod names;
pub mod overdue;
pub mod platform;
pub mod publish;
pub mod queue;
pub mod request;
pub mod store;

#[doc(hidden)]
pub use conflict::disjoint_text_edits;
pub use error::{Error, Result};
pub use git::{Git, Ident, Located};
pub use message::trailers;
pub(crate) use queue::rollback;
pub use store::Store;
