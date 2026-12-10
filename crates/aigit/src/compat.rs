//! Remaining CLI transitional compatibility shims whose callers live in files
//! owned by concurrent rounds (`mainhook/install.rs`).
//!
//! All other format-1 CLI compatibility shims (`migrate_legacy_dir_meta`,
//! `add_legacy_report_fields`, `legacy_wait_lock_held`) were removed when
//! `FORMAT` (`crates/aigit-core/src/store/schema.rs`) was raised to `"2"`.
//! Remove this module once `kfwd` removes `legacy_hook_chained`.

/// Transitional fallback for repositories initialized before
/// `aigit.mainHookChained` existed: detect whether an existing aigit hook
/// script chains a pre-existing user hook (`find_orig`).
///
/// Deletion condition: remove with the `reference-transaction` hook (`kfwd`).
pub(crate) fn legacy_hook_chained(bytes: &[u8]) -> bool {
    const MARKER: &[u8] = b"orig=\"$hook_dir/\"";
    bytes.windows(MARKER.len()).any(|window| window == MARKER)
}
