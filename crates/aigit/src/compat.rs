//! Centralized transitional compatibility for the CLI (`FORMAT = "1"`).
//!
//! All temporary CLI compatibility shims live here with explicit deletion
//! conditions so production modules (`workdir/`, `report.rs`, `origin.rs`)
//! stay free of scattered legacy branches.
//!
//! Items kept here:
//! 1. `migrate_legacy_dir_meta`: migrates pre-`origins` CLI `meta["dir:<change>"]`
//!    rows once per center using `meta["dir_meta_migrated"]`.
//!    Delete when `FORMAT` (`crates/aigit-core/src/store/schema.rs`) is next raised.
//! 2. `add_legacy_report_fields`: emits deprecated `"parked": false` in work
//!    reports for older plugins.
//!    Delete when the CLI JSON output version is next raised.
//! 3. Legacy `aigit-work.json` fields (`title`, `labels`): `workdir::State` uses
//!    `#[serde(default)]` and ignores them on read without persisting them back.
//! 4. `legacy_hook_chained`: detects pre-`aigit.mainHookChained` chained main
//!    hooks by scanning the installed script body for `orig="$hook_dir/"`.
//!    Delete when `FORMAT` (`crates/aigit-core/src/store/schema.rs`) is next raised.
//! 5. `legacy_wait_lock_held`: read-side compatibility for `aigit-wait.lock`
//!    held by an older `aigit` binary during rolling upgrade (`land` now writes
//!    a PID hold under `aigit-hold/`).
//!    Delete after the next stable release once pre-W19 binaries are retired.
use crate::workdir::worktree::derive_root_string;
use aigit_core::error::Result;
use aigit_core::store::{LegacyOrigin, Store, try_take};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::path::Path;

/// Migrate legacy `meta["dir:<change>"]` rows written by older CLIs (both
/// `{"dir","id"}` JSON and pre-`a7409bf` raw paths) into the kernel's `origins`
/// table once per center, gated by `meta["dir_meta_migrated"]`.
///
/// Delete when `FORMAT` (`crates/aigit-core/src/store/schema.rs`) is next raised.
pub(crate) fn migrate_legacy_dir_meta(store: &Store) -> Result<()> {
    if store.dir_meta_migrated()? {
        return Ok(());
    }
    let legacy = store.legacy_dir_metas()?;
    if legacy.is_empty() {
        store.apply_legacy_dir_origins(&[])?;
        return Ok(());
    }
    let machine = store.machine_id()?;
    // Resolve worktree paths from disk outside the SQLite write lock.
    let prepared: Vec<LegacyOrigin> = legacy
        .into_iter()
        .map(|(key, note)| {
            let change = key["dir:".len()..].to_string();
            let (git_dir, id) = parse_legacy_note(&note);
            let path = derive_root_string(store, &git_dir);
            LegacyOrigin {
                key,
                change,
                machine: machine.clone(),
                path,
                git_dir,
                id,
            }
        })
        .collect();
    store.apply_legacy_dir_origins(&prepared)
}

fn parse_legacy_note(note: &str) -> (String, Option<String>) {
    match serde_json::from_str::<Value>(note) {
        Ok(v) if v["dir"].is_string() => (
            v["dir"].as_str().unwrap_or("").to_string(),
            v["id"].as_str().map(str::to_string),
        ),
        // An absolute path alone, written up to a7409bf.
        _ => (note.to_string(), None),
    }
}

/// Append deprecated compatibility fields to a work report JSON object.
///
/// Delete `"parked"` when the CLI JSON output format is next given a new version.
pub(crate) fn add_legacy_report_fields(map: &mut Map<String, Value>) {
    map.insert("parked".into(), json!(false));
}

/// Transitional fallback for repositories initialized before
/// `aigit.mainHookChained` existed: detect whether an existing aigit hook
/// script chains a pre-existing user hook (`find_orig`).
///
/// Deletion condition: remove when `FORMAT` (`crates/aigit-core/src/store/schema.rs`)
/// is next raised and pre-`aigit.mainHookChained` installs are no longer migrated.
pub(crate) fn legacy_hook_chained(bytes: &[u8]) -> bool {
    const MARKER: &[u8] = b"orig=\"$hook_dir/\"";
    bytes.windows(MARKER.len()).any(|window| window == MARKER)
}

/// Transitional read-side compatibility for `aigit-wait.lock` held by an older
/// `aigit` binary during rolling upgrade (`land` now uses a PID hold under
/// `aigit-hold/`).
///
/// Deletion condition: remove after the next stable release once pre-W19
/// binaries are no longer upgraded in place.
pub(crate) fn legacy_wait_lock_held(gitdir: &Path) -> Result<bool> {
    let Ok(waiting) = File::open(gitdir.join("aigit-wait.lock")) else {
        return Ok(false);
    };
    Ok(!try_take(&waiting)?)
}
