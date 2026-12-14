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
    let (state, orig, post_chained) = install_post_commit(center, configured.as_deref())?;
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

/// Read-only hook health used by `aigit status`.
///
/// A missing or stale wrapper is reported as a value so callers such as
/// `aigit-setup` can plan the existing-center repair without running a write
/// command during planning. A current wrapper remains `null`, preserving the
/// compact status shape used by existing callers.
pub(super) fn inspect(center: &Center, dir: &Path) -> Result<Option<Value>> {
    if let Some((path, why)) = hooks_elsewhere(center, dir)? {
        return Ok(Some(json!({
            "state": "skipped",
            "hooks_path": path,
            "why": why,
        })));
    }

    let hooks_dir = center.git.common.join("hooks");
    let hook_path = hooks_dir.join(post_commit::HOOK_NAME);
    let bytes = match fs::read(&hook_path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(Some(json!({
                "state": "missing",
                "why": format!("{} 不存在", hook_path.display()),
            })));
        }
        Err(e) => return Err(e.into()),
    };
    let meta = fs::symlink_metadata(&hook_path)?;
    if !meta.file_type().is_file() {
        return Ok(Some(json!({
            "state": "invalid",
            "why": format!("{} 不是普通文件", hook_path.display()),
        })));
    }

    let header = platform::shell_script(&format!("{}\n", post_commit::MARKER));
    if !bytes.starts_with(header.as_bytes()) {
        return Ok(Some(json!({
            "state": "missing",
            "why": format!("{} 还不是 aigit 主检出钩子", hook_path.display()),
        })));
    }

    let configured = center.git.config(git::MAIN_HOOK_CHAINED)?;
    let script = String::from_utf8_lossy(&bytes);
    let original = match chained_original(
        &hooks_dir,
        &script,
        post_commit::ORIG_NAME,
        configured
            .as_deref()
            .is_some_and(|cfg| git::hook_is_chained(cfg, post_commit::HOOK_NAME)),
    ) {
        Ok(original) => original,
        Err(error) => {
            return Ok(Some(json!({
                "state": "invalid",
                "why": error.message,
            })));
        }
    };
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| platform::shell_path(&path));
    let expected = platform::shell_script(&post_commit::build_script(
        exe.as_deref(),
        original.as_deref(),
    ));
    if bytes == expected.as_bytes() {
        Ok(None)
    } else {
        Ok(Some(json!({
            "state": "outdated",
            "why": format!("{} 需要升级", hook_path.display()),
        })))
    }
}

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
    if let Some(line) = script.lines().find(|line| line.starts_with("orig=")) {
        if let Some(name) = line
            .strip_prefix("orig=\"$hook_dir/\"'")
            .and_then(|name| name.strip_suffix('\''))
            .filter(|name| valid(name))
        {
            return Ok(Some(name.into()));
        }
        return err("hook", "post-commit 未指明有效的原钩子文件名");
    }
    if !chained {
        return Ok(None);
    }
    err(
        "hook",
        format!(
            "串联的钩子未指明原文件名，请检查 {} 中的 {prefix} 备份",
            dir.display()
        ),
    )
}

/// Install one hook: returns `(state, backup_name, is_chained)`.
fn install_post_commit(
    center: &Center,
    configured_chained: Option<&str>,
) -> Result<(&'static str, Option<String>, bool)> {
    let (name, orig_name) = (post_commit::HOOK_NAME, post_commit::ORIG_NAME);
    let header = platform::shell_script(&format!("{}\n", post_commit::MARKER));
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
                Ok(bytes) if bytes.starts_with(header.as_bytes()) => {
                    let script = String::from_utf8_lossy(&bytes);
                    let original = chained_original(
                        &hooks_dir,
                        &script,
                        orig_name,
                        configured_chained.is_some_and(|cfg| git::hook_is_chained(cfg, name)),
                    )?;
                    let now = platform::shell_script(&post_commit::build_script(
                        exe.as_deref(),
                        original.as_deref(),
                    ));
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
    let body = post_commit::build_script(exe.as_deref(), orig.as_deref());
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
