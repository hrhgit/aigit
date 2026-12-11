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

/// Transitional center database upgrade entry point (format 1 or 2 -> 3).
/// Deletion condition: remove once `/srv/aigit` has switched to format 3 and
/// one stable release has been cut afterward.
pub mod upgrade {
    use crate::error::Result;
    use serde_json::Value;
    use std::path::Path;

    /// Inspect (`dry_run: true`) or atomically upgrade the kernel SQLite
    /// database under `<common>/aigit`.
    pub fn run(common: &Path, dry_run: bool) -> Result<Value> {
        crate::store::upgrade::run(common, dry_run)
    }
}
