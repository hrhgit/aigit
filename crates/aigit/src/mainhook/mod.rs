//! Main-checkout hooks (`主检出钩子`) installed by `aigit init`
//! (`post-commit` and `reference-transaction`), plus their shared shell/config
//! helpers and crash-recovery journal.
mod install;
pub(crate) mod journal;
mod post_commit;
mod ref_moved;

pub use install::install;
pub use ref_moved::dropped_text;

use aigit_core::error::Result;
use aigit_core::{Git, Store, git};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn enabled(git: &Git) -> bool {
    git.config_bool("aigit.mainHook", true)
}

pub(super) fn skip(reason: &str) -> Value {
    json!({"action": "skip", "reason": reason})
}

pub(super) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Lines that set `$aigit` to the aigit program to run, or to nothing.
pub(super) fn find_aigit(exe: Option<&str>) -> Vec<String> {
    let mut lines = vec![
        "aigit=\"\"".to_string(),
        "if [ -n \"${AIGIT_EXE:-}\" ] && [ -x \"$AIGIT_EXE\" ]; then".to_string(),
        "  aigit=\"$AIGIT_EXE\"".to_string(),
    ];
    if let Some(exe) = exe {
        let quoted = sh_quote(exe);
        lines.push(format!("elif [ -x {quoted} ]; then"));
        lines.push(format!("  aigit={quoted}"));
    }
    lines.extend([
        "elif command -v aigit >/dev/null 2>&1; then".to_string(),
        "  aigit=\"aigit\"".to_string(),
        "fi".to_string(),
    ]);
    lines
}

/// Lines that set `$orig` to the hook that was there before ours.
pub(super) fn find_orig(orig_name: &str) -> Vec<String> {
    vec![
        "case \"$0\" in".to_string(),
        "  */*) hook_dir=\"${0%/*}\" ;;".to_string(),
        "  *) hook_dir=\".\" ;;".to_string(),
        "esac".to_string(),
        format!("orig=\"$hook_dir/\"{}", sh_quote(orig_name)),
    ]
}

/// When `core.hooksPath` keeps our hooks out: the path, and why that matters.
pub(super) fn hooks_elsewhere(store: &Store, dir: &Path) -> Result<Option<(String, String)>> {
    let Some(path) = store.git.at(dir).config("core.hooksPath")? else {
        return Ok(None);
    };
    let branch = &store.main_branch;
    let why = format!(
        "仓库设置了 core.hooksPath（{path}），钩子目录在别处，aigit 不改动那里的文件；在 {branch} 分支上的 git 提交会在下一条 aigit 命令时对齐"
    );
    Ok(Some((path, why)))
}

/// Report for `aigit status` when `core.hooksPath` prevents installing our hooks.
pub fn status(store: &Store, dir: &Path) -> Result<Option<Value>> {
    let found = hooks_elsewhere(store, dir)?;
    Ok(found.map(|(path, why)| json!({"state": "skipped", "hooks_path": path, "why": why})))
}

/// Dispatch `aigit main-hook [--moved]`: exits quietly when nested inside a git
/// that aigit itself started, and never fails an already-finished git action.
pub fn dispatch(dir: Option<&Path>, moved: bool) -> Value {
    if std::env::var_os(git::NESTED).is_some() {
        return skip("nested");
    }
    match dir
        .map(std::path::absolute)
        .unwrap_or_else(std::env::current_dir)
    {
        Ok(dir) if moved => ref_moved::run(&dir),
        Ok(dir) => post_commit::run(&dir),
        Err(e) => {
            let which = if moved {
                "主检出钩子（reference-transaction）"
            } else {
                "主检出钩子（post-commit）"
            };
            eprintln!("aigit: {which}没能确定当前目录：{e}");
            json!({"action": "error", "error": e.to_string()})
        }
    }
}
