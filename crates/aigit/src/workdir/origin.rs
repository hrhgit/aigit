//! Reading local work-directory origins from the kernel's `origins` table,
//! plus one-shot transitional migration of legacy CLI `meta["dir:<change>"]` rows.
use aigit_core::error::Result;
use aigit_core::store::{Store, now, one, rows};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

/// An open change that originated from a work directory on this machine.
pub(super) struct LocalOrigin {
    pub change: String,
    pub git_dir: String,
    pub id: Option<String>,
}

/// Open changes originating from work directories on this machine, read from
/// the kernel's `origins` table joined with `changes`.
pub(super) fn open_local_origins(store: &Store) -> Result<Vec<LocalOrigin>> {
    migrate_legacy_dir_meta(store)?;
    let machine = store.machine_id()?;
    let sql = "SELECT o.change_id, o.dir
               FROM origins o
               JOIN changes c ON c.id = o.change_id
               WHERE c.state = 'open'
               ORDER BY o.change_id";
    let mut out = vec![];
    for (change, raw) in rows::<(String, String)>(&store.db, sql, [])? {
        let Ok(dir) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if dir["machine"].as_str() != Some(machine.as_str()) {
            continue;
        }
        let Some(git_dir) = dir["git_dir"].as_str() else {
            continue;
        };
        let id = dir["id"].as_str().map(str::to_string);
        out.push(LocalOrigin {
            change,
            git_dir: git_dir.to_string(),
            id,
        });
    }
    Ok(out)
}

/// Open changes originating from the work directory with `dir_id` on this
/// machine that have never been closed (nor reopened by a revert). Used only
/// by `worked_here()` to recover a lost/corrupted/rewound `aigit-work.json`
/// without rebinding a directory to a change it already finished and forgot.
pub(super) fn unclosed_dir_changes(store: &Store, dir_id: &str) -> Result<Vec<String>> {
    migrate_legacy_dir_meta(store)?;
    let machine = store.machine_id()?;
    let sql = "SELECT c.id
               FROM changes c
               JOIN origins o ON o.change_id = c.id
               WHERE c.state = 'open'
                 AND json_extract(o.dir, '$.machine') = ?1
                 AND json_extract(o.dir, '$.id') = ?2
                 AND NOT EXISTS (
                   SELECT 1 FROM events e
                   WHERE e.change_id = c.id
                     AND (e.kind = 'closed'
                          OR (e.kind = 'reverted' AND json_extract(e.data, '$.reopened') = 1))
                 )
               ORDER BY c.id";
    Ok(
        rows::<(String,)>(&store.db, sql, [machine.as_str(), dir_id])?
            .into_iter()
            .map(|(id,)| id)
            .collect(),
    )
}

/// Transitional compat: migrate legacy `meta["dir:<change>"]` rows written by
/// older CLIs (both `{"dir","id"}` JSON and pre-`a7409bf` raw paths) into the
/// kernel's `origins` table once, then remove all `dir:*` keys from `meta`.
///
/// Delete when `FORMAT` (`crates/aigit-core/src/store.rs`) is next raised:
/// centers from older versions will no longer be opened then.
fn migrate_legacy_dir_meta(store: &Store) -> Result<()> {
    let has_legacy = one::<i64>(
        &store.db,
        "SELECT 1 FROM meta WHERE key >= 'dir:' AND key < 'dir;' LIMIT 1",
        [],
    )?
    .is_some();
    if !has_legacy {
        return Ok(());
    }
    let machine = store.machine_id()?;
    let common = &store.git.common;
    store.write(|db| {
        let legacy = rows::<(String, String)>(
            db,
            "SELECT key, value FROM meta WHERE key >= 'dir:' AND key < 'dir;' ORDER BY key",
            [],
        )?;
        let at = now();
        for (key, note) in legacy {
            let change = &key["dir:".len()..];
            if one::<i64>(db, "SELECT 1 FROM changes WHERE id=?1", [change])?.is_none() {
                continue;
            }
            let (git_dir, id) = parse_legacy_note(&note);
            let path = resolve_worktree_path(common, &git_dir);
            let dir = json!({
                "machine": machine,
                "path": path,
                "git_dir": git_dir,
                "id": id,
            });
            db.execute(
                "INSERT OR IGNORE INTO origins(change_id, dir, time) VALUES(?1, ?2, ?3)",
                (change, dir.to_string(), at),
            )?;
        }
        db.execute("DELETE FROM meta WHERE key >= 'dir:' AND key < 'dir;'", [])?;
        Ok(())
    })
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
