//! Remaining transitional compatibility shims whose callers live in files owned
//! by concurrent rounds (`inside/write.rs`, `store/reconcile.rs`).
//!
//! All format-1 SQLite schema/backfill migrations and legacy `meta["dir:*"]`
//! helpers were removed when `FORMAT` (`store/schema.rs`) was raised to `"2"`.
//! Remove this module once `kfwd` drops the two callers below.
use crate::error::Result;
use rusqlite::Connection;

/// Legacy comment written by older `aigit init` into unchained
/// `reference-transaction` hooks before `aigit.mainHookChained` existed.
///
/// Deletion condition: remove with the `reference-transaction` hook (`kfwd`).
const LEGACY_BRANCHES_ONLY: &str = "# aigit: only refs/heads/ moves are looked at";

/// Transitional fallback when `aigit.mainHookChained` is unset: treat a
/// `reference-transaction` hook file as skippable for `refs/aigit/*` writes
/// only when it does not exist or still carries `LEGACY_BRANCHES_ONLY`.
///
/// Deletion condition: remove with the `reference-transaction` hook (`kfwd`).
pub(crate) fn legacy_ref_hook_skippable(path: &std::path::Path) -> bool {
    use gix::bstr::ByteSlice;
    match std::fs::read(path) {
        Ok(bytes) => bytes
            .lines()
            .any(|line| line.trim_end() == LEGACY_BRANCHES_ONLY.as_bytes()),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Transitional fallback for rollback commits made before `Aigit-Rollback-Upto`
/// existed: settle local rollback entries only by exact candidate commit id.
///
/// Deletion condition: remove once `store/reconcile.rs` (owned by `kfwd`) drops
/// its fallback branch.
pub(crate) fn settle_legacy_rollback(db: &Connection, commit: &str) -> Result<Vec<i64>> {
    super::reconcile::landed_candidate(db, commit)
}
