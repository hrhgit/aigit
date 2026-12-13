//! aigit kernel: a library that operates on one data directory (`<git-common-dir>/aigit`).
//!
//! It does four things: record versions with their base, detect conflicts,
//! queue and atomically land candidates, and check verdicts before landing.
mod advance;
mod conflict;
pub mod error;
mod events;
pub mod git;
mod inside;
mod merges;
mod message;
pub mod names;
pub mod platform;
mod platform_locks;
mod platform_util;
mod publish;
mod queue;
pub mod request;
pub mod store;

#[doc(hidden)]
pub use error::{Error, Result};
pub use git::{
    ExistingEntry, Git, Ident, Located, Merge, MergeAsk, RefUpdate, TreeEdit, TreeEditor, TreeMode,
};
pub use message::{CommitKind, CommitTrailers, trailers};
pub use store::Store;
