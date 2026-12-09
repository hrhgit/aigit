//! Center initialization check on top of `aigit_plugin_kit::git` repository discovery.

use aigit_plugin_kit::git::{MAIN_REF, resolve_ref_fast};
use std::path::{Path, PathBuf};

/// Resolve the aigit data directory (`<common>/aigit`, matching the kernel and
/// `docs/plugins/environment.md`; `AIGIT_DIR` is a read-only hint for shell hooks,
/// never an override) without probing kernel-internal SQLite files.
pub(super) fn resolve_data(common: &Path) -> Option<PathBuf> {
    let path = common.join("aigit");
    (path.is_dir() && is_initialized_center(&path, common)).then_some(path)
}

/// Check whether `<common>/aigit` belongs to an initialized aigit center:
/// - `aigit init` (`Store::init`) always creates `<common>/aigit/hooks/` as part
///   of the public layout (`docs/core/storage.md`), so checking it stays
///   zero-subprocess even on `reftable` repositories without peeking into
///   kernel-internal `state.db`.
/// - Fallback: check `refs/aigit/main` through kit's unified `resolve_ref_fast`
///   (single `packed-refs` parser + automatic `reftable` fallback).
fn is_initialized_center(data: &Path, common: &Path) -> bool {
    data.join("hooks").is_dir() || resolve_ref_fast(common, common, MAIN_REF).is_some()
}
