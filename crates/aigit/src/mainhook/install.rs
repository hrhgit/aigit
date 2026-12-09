//! Installing and upgrading the shared main-checkout hooks (`post-commit` and
//! `reference-transaction`).
use super::{hooks_elsewhere, post_commit, ref_moved};
use crate::mirror::branch;
use aigit_core::error::{Result, err};
use aigit_core::{Store, git, platform};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

fn has_marker(bytes: &[u8], marker: &str) -> bool {
    bytes
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
}

/// `orig_name`, or `orig_name.<n>` for the first n that is not taken.
fn pick_backup_name(hooks_dir: &Path, orig_name: &str) -> String {
    let name = |n: u64| match n {
        0 => orig_name.to_string(),
        n => format!("{orig_name}.{n}"),
    };
    let free = |name: &String| fs::symlink_metadata(hooks_dir.join(name)).is_err();
    (0..).map(name).find(free).expect("infinite counter")
}

fn format_chained(post_commit_chained: bool, ref_moved_chained: bool) -> &'static str {
    match (post_commit_chained, ref_moved_chained) {
        (false, false) => "none",
        (true, false) => post_commit::HOOK_NAME,
        (false, true) => ref_moved::HOOK_NAME,
        (true, true) => "post-commit,reference-transaction",
    }
}

/// Install the shared main-checkout hooks (`post-commit` and
/// `reference-transaction`) in `<git-common-dir>/hooks`.
///
/// Skips repositories with `core.hooksPath` configured (`why` says so).
/// Preserves an existing non-aigit hook by renaming it alongside ours
/// (`orig` / `moved_orig`) and calling it first, recording chained hooks in
/// `aigit.mainHookChained` so neither core nor re-runs need to scan hook
/// script bodies.
pub fn install(store: &Store, dir: &Path) -> Result<Value> {
    if let Some((path, why)) = hooks_elsewhere(store, dir)? {
        let why = format!("未安装主检出钩子（post-commit 与 reference-transaction）：{why}。");
        return Ok(json!({"state": "skipped", "hooks_path": path, "why": why}));
    }
    let _turn = branch::branch_lock(store, true)?;
    let configured = store.git.config(git::MAIN_HOOK_CHAINED)?;
    let (state, orig, post_chained) = install_one(
        store,
        post_commit::HOOK_NAME,
        post_commit::ORIG_NAME,
        post_commit::MARKER,
        post_commit::build_script,
        configured.as_deref(),
    )?;
    let (moved, moved_orig, moved_chained) = install_one(
        store,
        ref_moved::HOOK_NAME,
        ref_moved::ORIG_NAME,
        ref_moved::MARKER,
        ref_moved::build_script,
        configured.as_deref(),
    )?;
    let chained_value = format_chained(post_chained, moved_chained);
    if configured.as_deref() != Some(chained_value) {
        store
            .git
            .config_local_set(git::MAIN_HOOK_CHAINED, chained_value)?;
    }
    let mut said = json!({"state": state, "moved": moved});
    if let Some(orig) = orig {
        said["orig"] = json!(orig);
    }
    if let Some(moved_orig) = moved_orig {
        said["moved_orig"] = json!(moved_orig);
    }
    Ok(said)
}

type Build = fn(Option<&str>, Option<&str>) -> String;

/// Install one hook: returns `(state, backup_name, is_chained)`.
fn install_one(
    store: &Store,
    name: &str,
    orig_name: &str,
    marker: &str,
    build: Build,
    configured_chained: Option<&str>,
) -> Result<(&'static str, Option<String>, bool)> {
    let hooks_dir = store.git.common.join("hooks");
    let hook_path = hooks_dir.join(name);
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| platform::shell_path(&path));
    let mut upgraded = false;
    let orig = match fs::symlink_metadata(&hook_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
        Ok(meta) => {
            if meta.is_dir() {
                let text = format!("{} 是一个目录，没法安装 {name} 钩子", hook_path.display());
                return err("hook", text);
            }
            match fs::read(&hook_path) {
                // Ours, and alone: written again when this aigit would
                // write it differently, so a repository set up by an older
                // one gets what is new. One that chains a pre-existing hook
                // is left as it is.
                Ok(bytes) if has_marker(&bytes, marker) => {
                    let was_chained = match configured_chained {
                        Some(cfg) => git::hook_is_chained(cfg, name),
                        None => crate::compat::legacy_hook_chained(&bytes),
                    };
                    let now = platform::shell_script(&build(exe.as_deref(), None));
                    if was_chained || bytes == now.as_bytes() {
                        return Ok(("existing", None, was_chained));
                    }
                    upgraded = true;
                    None
                }
                _ => Some(pick_backup_name(&hooks_dir, orig_name)),
            }
        }
    };
    fs::create_dir_all(&hooks_dir)?;
    let body = build(exe.as_deref(), orig.as_deref());
    let tmp = hooks_dir.join(format!("{name}.aigit-tmp.{}", std::process::id()));
    platform::write_shell_script(&tmp, &body)?;
    // The one that was there steps aside first, and comes back if ours
    // cannot take its place.
    let orig_path = orig.as_ref().map(|name| hooks_dir.join(name));
    let aside = orig_path
        .as_ref()
        .map_or(Ok(()), |o| fs::rename(&hook_path, o));
    let placed = aside.and_then(|()| {
        fs::rename(&tmp, &hook_path).inspect_err(|_| {
            if let Some(o) = &orig_path {
                let _ = fs::rename(o, &hook_path);
            }
        })
    });
    if let Err(e) = placed {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    let is_chained = orig.is_some();
    Ok((
        if upgraded { "upgraded" } else { "installed" },
        orig,
        is_chained,
    ))
}
