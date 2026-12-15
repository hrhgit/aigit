//! 零写入核对与卸载主检出钩子（`<common_dir>/hooks/post-commit`），共享同一份 `orig=` 解析规则。
//!
//! 预演（`--dry-run`）与只读检查（`--check`）直接读取钩子文件与 `core.hooksPath` /
//! `aigit.mainHookChained`，绝不调用会触发主干对齐或清理的 `aigit status` 子进程。

use crate::repo::RepoContext;
use crate::{Error, Result, err, platform, program};
use aigit_plugin_kit::git::Git;
use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const HOOK_NAME: &str = "post-commit";
const ORIG_NAME: &str = "post-commit.aigit-orig";
const MARKER: &str = "# aigit-main-hook";
const HEADER: &str = "#!/bin/sh\n# aigit-main-hook\n";
const KEY_CHAINED: &str = "aigit.mainHookChained";
const NESTED_ENV: &str = "AIGIT_NESTED";

/// `--check` 对主检出钩子（`post-commit`）的只读核查结果（固定 JSON 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct MainHookCheck {
    pub ok: bool,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks_path: Option<String>,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HookState {
    Current,
    Skipped { hooks_path: String, why: String },
    Missing { why: String },
    Outdated { why: String },
    Invalid { why: String },
}

impl HookState {
    pub(crate) fn needs_refresh(&self) -> bool {
        matches!(
            self,
            Self::Missing { .. } | Self::Outdated { .. } | Self::Invalid { .. }
        )
    }

    /// 转换为 `--check` 报告条目；健康（`Current`）时返回 `None`（与 `aigit status` 对齐）。
    pub(crate) fn into_check(self) -> Option<MainHookCheck> {
        match self {
            Self::Current => None,
            Self::Skipped { hooks_path, why } => Some(MainHookCheck {
                ok: true,
                state: "skipped",
                hooks_path: Some(hooks_path),
                why,
            }),
            Self::Missing { why } => Some(MainHookCheck {
                ok: false,
                state: "missing",
                hooks_path: None,
                why,
            }),
            Self::Outdated { why } => Some(MainHookCheck {
                ok: false,
                state: "outdated",
                hooks_path: None,
                why,
            }),
            Self::Invalid { why } => Some(MainHookCheck {
                ok: false,
                state: "invalid",
                hooks_path: None,
                why,
            }),
        }
    }
}

/// 零写入核对主检出钩子是否需要刷新（供 `make_init_step` 在 `--dry-run` 与实跑中使用）。
pub(crate) fn needs_refresh(ctx: &RepoContext) -> Result<bool> {
    Ok(inspect(ctx)?.needs_refresh())
}

/// 零写入核对主检出钩子状态（供 `--dry-run` 与 `--check` 共用）。
pub(crate) fn inspect(ctx: &RepoContext) -> Result<HookState> {
    let Some(git) = &ctx.git else {
        return Ok(HookState::Missing {
            why: "钩子文件缺失，运行 aigit setup 补装".into(),
        });
    };
    if let Some(path) = git
        .config("core.hooksPath")?
        .filter(|p| !p.trim().is_empty())
    {
        let branch = git
            .config("aigit.main")?
            .filter(|b| !b.trim().is_empty())
            .unwrap_or_else(|| "main".into());
        let why = format!(
            "仓库设置了 core.hooksPath（{path}），钩子目录在别处，aigit 不改动那里的文件；在 {branch} 分支上的 git 提交会在下一条 aigit 命令时对齐"
        );
        return Ok(HookState::Skipped {
            hooks_path: path,
            why,
        });
    }
    let hooks_dir = git.common_dir.join("hooks");
    let hook_path = hooks_dir.join(HOOK_NAME);
    let meta = match fs::symlink_metadata(&hook_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(HookState::Missing {
                why: "钩子文件缺失，运行 aigit setup 补装".into(),
            });
        }
        Err(e) => return Err(e.into()),
        Ok(meta) => meta,
    };
    if meta.is_symlink() {
        return Ok(HookState::Missing {
            why: "运行 aigit setup 可保留并串联原钩子".into(),
        });
    }
    if !meta.is_file() {
        return Ok(HookState::Invalid {
            why: format!("{} 不是普通文件", hook_path.display()),
        });
    }
    let bytes = fs::read(&hook_path)?;
    if !bytes.starts_with(HEADER.as_bytes()) {
        return Ok(HookState::Missing {
            why: "运行 aigit setup 可保留并串联原钩子".into(),
        });
    }
    let chained = git
        .config(KEY_CHAINED)?
        .is_some_and(|cfg| hook_is_chained(&cfg, HOOK_NAME));
    let original =
        match parse_chained_original(&hooks_dir, &String::from_utf8_lossy(&bytes), chained) {
            Ok(orig) => orig,
            Err(e) => return Ok(HookState::Invalid { why: e.message }),
        };
    if !platform::is_executable(&meta) {
        return Ok(HookState::Outdated {
            why: "运行 aigit setup 刷新脚本和执行权限".into(),
        });
    }
    let candidates = expected_aigit_candidates();
    let matched = candidates.iter().any(|exe| {
        let script = build_script(exe.as_deref(), original.as_deref());
        bytes == script.as_bytes()
    });
    if matched {
        Ok(HookState::Current)
    } else {
        Ok(HookState::Outdated {
            why: "运行 aigit setup 刷新脚本和执行权限".into(),
        })
    }
}

/// 卸掉或恢复 `aigit` 安装的 `post-commit` 钩子（`--remove --purge` 调用），复用同一 `orig=` 解析规则。
pub(crate) fn remove_post_commit(g: &Git) -> Result<bool> {
    let hooks = g.common_dir.join("hooks");
    let hook = hooks.join(HOOK_NAME);
    let bytes = match fs::read(&hook) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let script = String::from_utf8_lossy(&bytes);
    if !script.starts_with(HEADER) {
        return Ok(false);
    }
    let chained = g
        .config_local(KEY_CHAINED)?
        .is_some_and(|cfg| hook_is_chained(&cfg, HOOK_NAME));
    if let Some(name) = parse_chained_original(&hooks, &script, chained)? {
        let orig = hooks.join(name);
        fs::rename(&orig, &hook)
            .map_err(|e| Error::new("io", format!("恢复原钩子 {} 失败：{e}", hook.display())))?;
    } else {
        fs::remove_file(&hook)
            .map_err(|e| Error::new("io", format!("删除钩子 {} 失败：{e}", hook.display())))?;
    }
    let _ = g.unset_local_config(KEY_CHAINED);
    Ok(true)
}

/// 唯一解析 `post-commit` 中串联原钩子备份名的入口（检查与卸载共用）。
pub(crate) fn parse_chained_original(
    hooks_dir: &Path,
    script: &str,
    chained: bool,
) -> Result<Option<String>> {
    let valid = |name: &str| {
        name == ORIG_NAME
            || name
                .strip_prefix(ORIG_NAME)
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
            "串联的钩子未指明原文件名，请检查 {} 中的 {ORIG_NAME} 备份",
            hooks_dir.display()
        ),
    )
}

fn hook_is_chained(value: &str, hook_name: &str) -> bool {
    value.split(',').any(|part| part.trim() == hook_name)
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// 与 `crates/aigit/src/mainhook/post_commit.rs::build_script` 保持逐字节一致。
fn build_script(exe: Option<&str>, orig: Option<&str>) -> String {
    let mut lines = vec![
        "#!/bin/sh".to_string(),
        MARKER.to_string(),
        "rc=0".to_string(),
    ];
    if let Some(orig_name) = orig {
        lines.extend([
            "case \"$0\" in".to_string(),
            "  */*) hook_dir=\"${0%/*}\" ;;".to_string(),
            "  *) hook_dir=\".\" ;;".to_string(),
            "esac".to_string(),
            format!("orig=\"$hook_dir/\"{}", sh_quote(orig_name)),
            "if [ -x \"$orig\" ]; then".to_string(),
            "  \"$orig\" \"$@\"".to_string(),
            "  rc=$?".to_string(),
            "fi".to_string(),
        ]);
    }
    lines.push(format!("[ -n \"${{{NESTED_ENV}:-}}\" ] && exit \"$rc\""));
    lines.extend([
        "aigit=\"\"".to_string(),
        "if [ -n \"${AIGIT_EXE:-}\" ] && [ -x \"$AIGIT_EXE\" ]; then".to_string(),
        "  aigit=\"$AIGIT_EXE\"".to_string(),
    ]);
    if let Some(exe) = exe {
        let quoted = sh_quote(exe);
        lines.push(format!("elif [ -x {quoted} ]; then"));
        lines.push(format!("  aigit={quoted}"));
    }
    lines.extend([
        "elif command -v aigit >/dev/null 2>&1; then".to_string(),
        "  aigit=\"aigit\"".to_string(),
        "fi".to_string(),
        "if [ -n \"$aigit\" ]; then".to_string(),
        "  \"$aigit\" main-hook || true".to_string(),
        "fi".to_string(),
        "exit \"$rc\"".to_string(),
    ]);
    lines.join("\n") + "\n"
}

fn expected_aigit_candidates() -> Vec<Option<String>> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let runnable = program::find_runnable_aigit();
    if let Some(ref p) = runnable {
        paths.push(p.clone());
    }
    // 兼容稳定软链（current/bin/aigit）与解链后的物理路径（如 v1/bin/aigit）：
    // 只要指向同一份程序文件，都视为当前最新钩子，避免无谓重写。
    if let Some(dir) = program::self_bin_dir()
        && let Some(sib) = aigit_plugin_kit::platform::find_in_dir(&dir, "aigit")
        && runnable
            .as_deref()
            .is_none_or(|r| platform::same_path(&sib, r))
    {
        paths.push(sib);
    }
    if let Some(ref p) = runnable
        && let Ok(canon) = fs::canonicalize(p)
    {
        paths.push(canon);
    }
    let mut out: Vec<Option<String>> = Vec::new();
    for p in paths {
        if let Some(s) = platform::shell_path(&p)
            && !out.iter().any(|x| x.as_deref() == Some(s.as_str()))
        {
            out.push(Some(s));
        }
    }
    if out.is_empty() {
        out.push(None);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_chained_original_validates_plain_numbered_and_rejects_broken() {
        let dir = Path::new("/tmp/hooks");
        assert_eq!(
            parse_chained_original(dir, "echo hi\n", false).unwrap(),
            None
        );
        assert!(parse_chained_original(dir, "echo hi\n", true).is_err());
        assert_eq!(
            parse_chained_original(dir, "orig=\"$hook_dir/\"'post-commit.aigit-orig'\n", true)
                .unwrap()
                .as_deref(),
            Some("post-commit.aigit-orig")
        );
        assert_eq!(
            parse_chained_original(dir, "orig=\"$hook_dir/\"'post-commit.aigit-orig.3'\n", true)
                .unwrap()
                .as_deref(),
            Some("post-commit.aigit-orig.3")
        );
        assert!(parse_chained_original(dir, "orig=broken\n", true).is_err());
        assert!(
            parse_chained_original(
                dir,
                "orig=\"$hook_dir/\"'post-commit.aigit-orig.abc'\n",
                true
            )
            .is_err()
        );
    }
}
