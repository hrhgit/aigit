//! Installing and upgrading the shared main-checkout hook (`post-commit`).
use super::{hooks_elsewhere, post_commit};
use crate::center::Center;
use crate::mirror::branch;
use aigit_core::error::{Result, err};
use aigit_core::{git, platform};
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

fn format_chained(post_commit_chained: bool) -> &'static str {
    if post_commit_chained {
        post_commit::HOOK_NAME
    } else {
        "none"
    }
}

/// Install the shared main-checkout hook (`post-commit`) in `<git-common-dir>/hooks`.
///
/// Skips repositories with `core.hooksPath` configured (`why` says so).
/// Preserves an existing non-aigit `post-commit` hook by renaming it alongside
/// ours (`orig`) and calling it first, recording chained state in
/// `aigit.mainHookChained`.
pub fn install(center: &Center, dir: &Path) -> Result<Value> {
    if let Some((path, why)) = hooks_elsewhere(center, dir)? {
        let why = format!("未安装主检出钩子（post-commit）：{why}。");
        return Ok(json!({"state": "skipped", "hooks_path": path, "why": why}));
    }
    let _turn = branch::branch_lock(center, true)?;
    let configured = center.git.config(git::MAIN_HOOK_CHAINED)?;
    let (state, orig, post_chained) = install_one(
        center,
        post_commit::HOOK_NAME,
        post_commit::ORIG_NAME,
        post_commit::MARKER,
        post_commit::build_script,
        configured.as_deref(),
    )?;
    let chained_value = format_chained(post_chained);
    if configured.as_deref() != Some(chained_value) {
        center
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

/// Original hooks may have numbered backups if an earlier install already occupied a name.
fn chained_original(
    dir: &Path,
    script: &str,
    prefix: &str,
    chained: bool,
) -> Result<Option<String>> {
    let valid = |n: &str| {
        n == prefix
            || n.strip_prefix(prefix)
                .and_then(|s| s.strip_prefix('.'))
                .is_some_and(|s| s.parse::<u64>().is_ok())
    };
    if let Some(n) = script
        .lines()
        .find_map(|line| line.strip_prefix("orig=\"$hook_dir/\""))
    {
        let name = n.trim_matches('\'');
        if valid(name) {
            return Ok(Some(name.into()));
        }
        return err("hook", format!("原钩子名称无效：{name}"));
    }
    if !chained {
        return Ok(None);
    }
    // Older chained scripts did not always name their backup. Upgrade only
    // when the saved original can be identified without ambiguity.
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        if let Some(n) = name.to_str().filter(|n| valid(n)) {
            found.push(n.to_owned());
        }
    }
    match found.as_slice() {
        [name] => Ok(Some(name.clone())),
        _ => err(
            "hook",
            format!(
                "无法确定原钩子，请检查 {} 中的 {prefix} 备份",
                dir.display()
            ),
        ),
    }
}

/// Install one hook: returns `(state, backup_name, is_chained)`.
fn install_one(
    center: &Center,
    name: &str,
    orig_name: &str,
    marker: &str,
    build: Build,
    configured_chained: Option<&str>,
) -> Result<(&'static str, Option<String>, bool)> {
    let hooks_dir = center.git.common.join("hooks");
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
                Ok(bytes) if has_marker(&bytes, marker) => {
                    let script = String::from_utf8_lossy(&bytes);
                    let original = chained_original(
                        &hooks_dir,
                        &script,
                        orig_name,
                        configured_chained.is_some_and(|cfg| git::hook_is_chained(cfg, name)),
                    )?;
                    let now = platform::shell_script(&build(exe.as_deref(), original.as_deref()));
                    if bytes == now.as_bytes() {
                        return Ok(("existing", None, original.is_some()));
                    }
                    upgraded = true;
                    original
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
    let orig_path = orig
        .as_ref()
        .filter(|_| !upgraded)
        .map(|name| hooks_dir.join(name));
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
