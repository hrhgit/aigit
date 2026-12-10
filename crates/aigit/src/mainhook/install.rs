//! Installing and upgrading the shared main-checkout hook (`post-commit`),
//! and removing any legacy aigit `reference-transaction` hook on re-init.
use super::{hooks_elsewhere, post_commit};
use crate::mirror::branch;
use aigit_core::error::{Result, err};
use aigit_core::{Store, git, platform};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

const LEGACY_MOVED_HOOK: &str = "reference-transaction";
const LEGACY_MOVED_MARKER: &str = "# aigit-moved-hook";

fn has_marker(bytes: &[u8], marker: &str) -> bool {
    bytes
        .windows(marker.len())
        .any(|window| window == marker.as_bytes())
}

/// Extract the single-quoted backup filename from `orig="$hook_dir/"'<name>'`.
fn parse_chained_orig(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let line = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("orig=\"$hook_dir/\""))?;
    let quoted = line.strip_prefix('\'')?.strip_suffix('\'')?;
    let name = quoted.replace("'\\''", "'");
    (!name.is_empty() && !name.contains(['/', '\\', '\0'])).then_some(name)
}

/// Remove a legacy aigit `reference-transaction` hook installed by an older
/// version, restoring any chained pre-existing user hook back into place.
fn remove_legacy_ref_hook(hooks_dir: &Path) -> Result<()> {
    let hook_path = hooks_dir.join(LEGACY_MOVED_HOOK);
    let meta = match fs::symlink_metadata(&hook_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
        Ok(meta) => meta,
    };
    if meta.is_dir() {
        return Ok(());
    }
    let Ok(bytes) = fs::read(&hook_path) else {
        return Ok(());
    };
    if !has_marker(&bytes, LEGACY_MOVED_MARKER) {
        return Ok(());
    }
    if let Some(orig_name) = parse_chained_orig(&bytes) {
        let orig_path = hooks_dir.join(&orig_name);
        if fs::symlink_metadata(&orig_path).is_ok() {
            if fs::rename(&orig_path, &hook_path).is_err() {
                fs::remove_file(&hook_path)?;
                fs::rename(&orig_path, &hook_path)?;
            }
            return Ok(());
        }
    }
    fs::remove_file(&hook_path)?;
    Ok(())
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

fn format_chained(post_commit_chained: bool) -> &'static str {
    if post_commit_chained {
        post_commit::HOOK_NAME
    } else {
        "none"
    }
}

/// Install the shared main-checkout hook (`post-commit`) in `<git-common-dir>/hooks`,
/// and strip any legacy aigit `reference-transaction` hook while preserving the
/// repository's own hook if one was chained.
///
/// Skips repositories with `core.hooksPath` configured (`why` says so).
/// Preserves an existing non-aigit `post-commit` hook by renaming it alongside
/// ours (`orig`) and calling it first, recording chained state in
/// `aigit.mainHookChained`.
pub fn install(store: &Store, dir: &Path) -> Result<Value> {
    if let Some((path, why)) = hooks_elsewhere(store, dir)? {
        let why = format!("未安装主检出钩子（post-commit）：{why}。");
        return Ok(json!({"state": "skipped", "hooks_path": path, "why": why}));
    }
    let _turn = branch::branch_lock(store, true)?;
    remove_legacy_ref_hook(&store.git.common.join("hooks"))?;
    let configured = store.git.config(git::MAIN_HOOK_CHAINED)?;
    let (state, orig, post_chained) = install_one(
        store,
        post_commit::HOOK_NAME,
        post_commit::ORIG_NAME,
        post_commit::MARKER,
        post_commit::build_script,
        configured.as_deref(),
    )?;
    let chained_value = format_chained(post_chained);
    if configured.as_deref() != Some(chained_value) {
        store
            .git
            .config_local_set(git::MAIN_HOOK_CHAINED, chained_value)?;
    }
    let mut said = json!({"state": state});
    if let Some(orig) = orig {
        said["orig"] = json!(orig);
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
                    let was_chained =
                        configured_chained.is_some_and(|cfg| git::hook_is_chained(cfg, name));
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
