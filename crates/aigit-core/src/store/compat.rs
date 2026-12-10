//! Remaining transitional compatibility shim whose caller lives in
//! `store/reconcile.rs`.
//!
//! All format-1 SQLite schema/backfill migrations and legacy `meta["dir:*"]`
//! helpers were removed when `FORMAT` (`store/schema.rs`) was raised to `"2"`.
use crate::error::Result;
use rusqlite::Connection;

/// Transitional fallback for rollback commits made before `Aigit-Rollback-Upto`
/// existed: settle local rollback entries only by exact candidate commit id.
///
/// Deletion condition: remove once `store/reconcile.rs` (owned by `kfwd`) drops
/// its fallback branch.
pub(crate) fn settle_legacy_rollback(db: &Connection, commit: &str) -> Result<Vec<i64>> {
    super::reconcile::landed_candidate(db, commit)
}
