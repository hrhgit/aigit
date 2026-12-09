//! Installing and upgrading the shared `post-commit` and `reference-transaction` hooks.
use super::{hooks_elsewhere, post_commit, ref_moved};
use crate::mirror::branch;
use aigit_core::error::{Result, err};
use aigit_core::{Store, platform};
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

/// Whether a hook of ours hands each call to one that was there before
/// (`find_orig`).
fn chained(bytes: &[u8]) -> bool {
    has_marker(bytes, "orig=\"$hook_dir/\"")
}

/// Install the shared `post-commit` hook in `<git-common-dir>/hooks`, and
/// the `reference-transaction` hook beside it (`ref_moved.rs`, `moved`).
///
/// Skips repositories with `core.hooksPath` configured (`why` says so).
/// Preserves an existing non-aigit hook by renaming it alongside ours
/// (`orig` / `moved_orig`) and calling it first. Safe to call repeatedly: an
/// already-installed hook is left alone, unless it is ours alone and this
/// aigit writes it differently (state `upgraded`).
pub fn install(store: &Store, dir: &Path) -> Result<Value> {
    if let Some((path, why)) = hooks_elsewhere(store, dir)? {
        let why = format!("未安装 post-commit 与 reference-transaction 钩子：{why}。");
        return Ok(json!({"state": "skipped", "hooks_path": path, "why": why}));
    }
    let _turn = branch::branch_lock(store, true)?;
    let (state, orig) = install_one(
        store,
        post_commit::HOOK_NAME,
        post_commit::ORIG_NAME,
        post_commit::MARKER,
        post_commit::build_script,
    )?;
    let (moved, moved_orig) = install_one(
        store,
        ref_moved::HOOK_NAME,
        ref_moved::ORIG_NAME,
        ref_moved::MARKER,
        ref_moved::build_script,
    )?;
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

/// Install one hook: returns the state and where one that was there went.
fn install_one(
    store: &Store,
    name: &str,
    orig_name: &str,
    marker: &str,
    build: Build,
) -> Result<(&'static str, Option<String>)> {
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
                // one gets what is new. One that calls a hook from before
                // is left as it is: which one it calls is in it.
                Ok(bytes) if has_marker(&bytes, marker) => {
                    let now = platform::shell_script(&build(exe.as_deref(), None));
                    if chained(&bytes) || bytes == now.as_bytes() {
                        return Ok(("existing", None));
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
    Ok((if upgraded { "upgraded" } else { "installed" }, orig))
}
