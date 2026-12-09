//! aigit kernel: a library that operates on one data directory (`<git-common-dir>/aigit`).
//!
//! It does four things: record versions with their base, detect conflicts,
//! queue and atomically land candidates, and ask a hook before landing.
pub mod advance;
mod conflict;
pub mod dropped;
pub mod error;
pub mod events;
pub mod git;
pub mod hook;
mod hook_locate;
mod inside;
mod landing;
pub mod locks;
mod merges;
mod message;
pub mod names;
pub mod overdue;
pub mod platform;
mod platform_util;
pub mod publish;
pub mod queue;
pub mod request;
pub mod store;

#[doc(hidden)]
pub use error::{Error, Result};
pub use git::{
    ExistingEntry, Git, Ident, Located, Merge, MergeAsk, RefUpdate, TreeEdit, TreeEditor, TreeMode,
};
pub use message::trailers;
pub(crate) use queue::rollback;
pub use store::Store;
