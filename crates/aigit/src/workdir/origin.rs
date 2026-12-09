//! Which changes this machine's work directories are at work on, as the
//! kernel's `origins` says (`attached`), plus one-shot transitional migration
//! of legacy CLI `meta["dir:<change>"]` rows.
use aigit_core::error::Result;
use aigit_core::store::{LegacyOrigin, LocalOrigin, Store};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// The changes this machine's work directories are at work on, but for
/// those with a landing on its way.
pub(super) fn attached_here(store: &Store) -> Result<Vec<LocalOrigin>> {
    migrate_legacy_dir_meta(store)?;
    let machine = store.machine_id()?;
    store.attached_on(&machine)
}

/// The changes the work directory with `dir_id` on this machine is at work
/// on. Used by `worked_here()` to recover a lost/corrupted/rewound
/// `aigit-work.json`: by the same record `close_gone` reads, so a change
/// this directory finished (closed, or opened again by a revert since) is
/// not bound to it again.
pub(super) fn attached_to(store: &Store, dir_id: &str) -> Result<Vec<String>> {
    migrate_legacy_dir_meta(store)?;
    let machine = store.machine_id()?;
    store.attached_to(&machine, dir_id)
}

/// Transitional compat: migrate legacy `meta["dir:<change>"]` rows written by
/// older CLIs (both `{"dir","id"}` JSON and pre-`a7409bf` raw paths) into the
/// kernel's `origins` table once, removing exactly the keys migrated. Looked
/// for once per process.
///
/// Delete when `FORMAT` (`crates/aigit-core/src/store/mod.rs`) is next raised:
/// centers from older versions will no longer be opened then.
fn migrate_legacy_dir_meta(store: &Store) -> Result<()> {
    thread_local! {
        static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if DONE.with(std::cell::Cell::get) {
        return Ok(());
    }
    let legacy = store.legacy_dir_metas()?;
    if legacy.is_empty() {
        DONE.with(|d| d.set(true));
        return Ok(());
    }
    let machine = store.machine_id()?;
    let common = &store.git.common;
    // Resolve worktree paths from disk outside the SQLite write lock.
    let prepared: Vec<LegacyOrigin> = legacy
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
            LegacyOrigin {
                key,
                change,
                dir: dir.to_string(),
                machine: machine.clone(),
                git_dir,
                id,
            }
        })
        .collect();
    store.apply_legacy_dir_origins(&prepared)?;
    DONE.with(|d| d.set(true));
    Ok(())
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
