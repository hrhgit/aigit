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

/// Both the read-only check and the installer must agree on the wrapper and
/// the original hook it chains. Only installation chooses a new backup name.
enum PostCommit {
    Missing,
    UserHook,
    Current(Option<String>),
    Outdated(Option<String>),
}

fn wrapper(original: Option<&str>) -> String {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|path| platform::shell_path(&path));
    post_commit::build_script(exe.as_deref(), original)
}

fn inspect(hooks_dir: &Path, configured: Option<&str>) -> Result<PostCommit> {
    let path = hooks_dir.join(post_commit::HOOK_NAME);
    let meta = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(PostCommit::Missing),
        Err(e) => return Err(e.into()),
        Ok(meta) => meta,
    };
    if meta.is_symlink() {
        return Ok(PostCommit::UserHook);
    }
    if !meta.is_file() {
        return err("hook", format!("{} 不是普通文件", path.display()));
    }
    let bytes = fs::read(&path)?;
    let header = platform::shell_script(&format!("{}\n", post_commit::MARKER));
    if !bytes.starts_with(header.as_bytes()) {
        return Ok(PostCommit::UserHook);
    }
    let original = chained_original(
        hooks_dir,
        &String::from_utf8_lossy(&bytes),
        post_commit::ORIG_NAME,
        configured.is_some_and(|cfg| git::hook_is_chained(cfg, post_commit::HOOK_NAME)),
    )?;
    let executable = !platform::DEFAULT_FILE_MODE || platform::is_executable(&meta);
    let expected = platform::shell_script(&wrapper(original.as_deref()));
    if executable && bytes == expected.as_bytes() {
        Ok(PostCommit::Current(original))
    } else {
        Ok(PostCommit::Outdated(original))
    }
}

/// A healthy wrapper needs no diagnostic in `aigit status`.
pub fn status(center: &Center, dir: &Path) -> Result<Option<Value>> {
    if let Some((path, why)) = hooks_elsewhere(center, dir)? {
        return Ok(Some(json!({
            "state": "skipped",
            "hooks_path": path,
            "why": why,
        })));
    }

    let hooks_dir = center.git.common.join("hooks");
    let configured = center.git.config(git::MAIN_HOOK_CHAINED)?;
    let (state, why) = match inspect(&hooks_dir, configured.as_deref()) {
        Ok(PostCommit::Current(_)) => return Ok(None),
        Ok(PostCommit::Missing) => ("missing", "钩子文件缺失，运行 aigit setup 补装".into()),
        Ok(PostCommit::UserHook) => ("missing", "运行 aigit setup 可保留并串联原钩子".into()),
        Ok(PostCommit::Outdated(_)) => ("outdated", "运行 aigit setup 刷新脚本和执行权限".into()),
        Err(error) => ("invalid", error.message),
    };
    Ok(Some(json!({"state": state, "why": why})))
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
    let name = post_commit::HOOK_NAME;
    let hooks_dir = center.git.common.join("hooks");
    let hook_path = hooks_dir.join(name);
    let (orig, upgraded) = match inspect(&hooks_dir, configured_chained)? {
        PostCommit::Missing => (None, false),
        PostCommit::UserHook => (
            Some(pick_backup_name(&hooks_dir, post_commit::ORIG_NAME)),
            false,
        ),
        PostCommit::Current(orig) => return Ok(("existing", None, orig.is_some())),
        PostCommit::Outdated(orig) => (orig, true),
    };
    fs::create_dir_all(&hooks_dir)?;
    let body = wrapper(orig.as_deref());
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
