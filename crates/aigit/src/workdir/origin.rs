//! Reading local work-directory origins from the kernel's `origins` table,
//! plus one-shot transitional migration of legacy CLI `meta["dir:<change>"]` rows.
use aigit_core::error::Result;
use aigit_core::store::{LocalOrigin, Store};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// Open changes originating from work directories on this machine, read from
/// the kernel's `origins` table joined with `changes`.
pub(super) fn open_local_origins(store: &Store) -> Result<Vec<LocalOrigin>> {
    migrate_legacy_dir_meta(store)?;
    let machine = store.machine_id()?;
    store.open_local_origins(&machine)
}

/// Open changes originating from the work directory with `dir_id` on this
/// machine that have never been closed (nor reopened by a revert). Used only
/// by `worked_here()` to recover a lost/corrupted/rewound `aigit-work.json`
/// without rebinding a directory to a change it already finished and forgot.
pub(super) fn unclosed_dir_changes(store: &Store, dir_id: &str) -> Result<Vec<String>> {
    migrate_legacy_dir_meta(store)?;
    let machine = store.machine_id()?;
    store.unclosed_dir_changes(&machine, dir_id)
}

/// Transitional compat: migrate legacy `meta["dir:<change>"]` rows written by
/// older CLIs (both `{"dir","id"}` JSON and pre-`a7409bf` raw paths) into the
/// kernel's `origins` table once, then remove all `dir:*` keys from `meta`.
///
/// Delete when `FORMAT` (`crates/aigit-core/src/store/mod.rs`) is next raised:
/// centers from older versions will no longer be opened then.
fn migrate_legacy_dir_meta(store: &Store) -> Result<()> {
    let legacy = store.legacy_dir_metas()?;
    if legacy.is_empty() {
        return Ok(());
    }
    let machine = store.machine_id()?;
    let common = &store.git.common;
    // Resolve worktree paths from disk outside the SQLite write lock.
    let prepared: Vec<(String, String)> = legacy
        .into_iter()
        .map(|(key, note)| {
            let change = key["dir:".len()..].to_string();
            let (git_dir, id) = parse_legacy_note(&note);
            let path = resolve_worktree_path(common, &git_dir);
            let dir = json!({
                "machine": machine,
                "path": path,
                "git_dir": git_dir,
                "id": id,
            });
            (change, dir.to_string())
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

/// Best-effort worktree root path for a migrated `git_dir` entry so `show`'s
/// `dir.gone` can still check the working tree path on disk.
fn resolve_worktree_path(common: &Path, git_dir: &str) -> Option<String> {
    if git_dir == "." {
        return common.parent().map(|p| p.to_string_lossy().into_owned());
    }
    let gitdir = common.join(git_dir);
    let pointer = fs::read_to_string(gitdir.join("gitdir")).ok()?;
    let dot_git = Path::new(pointer.trim());
    let root = dot_git.parent()?;
    Some(root.to_string_lossy().into_owned())
}
