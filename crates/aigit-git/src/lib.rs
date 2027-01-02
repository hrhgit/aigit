//! Git operations shared by the command line and independent plugins.
//! The default build contains only environment checks and data formats.
//! An inconclusive in-process answer is returned as None for the caller
//! to rerun the original Git command with its own environment and policy.
pub mod containment;
mod env;
pub use env::local_config_unchanged;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(feature = "read")]
mod repository;
#[cfg(feature = "index")]
pub use repository::PlainIndex;
#[cfg(feature = "read")]
pub use repository::{
    DiffKind, ExistingEntry, Located, RefCheck, Repository, TreeChange, TreeMode, locate,
};
#[cfg(feature = "read")]
pub mod query;

/// Environment variables that redirect git to another repository or object store.
/// Canonical list is documented in `docs/plugins/environment.md` (shared with `aigit-plugin-kit`).
pub const LOCATION_VARS: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_PREFIX",
];

/// Build a noninteractive Git command using the caller's executable.
/// Drop inherited repository locations before the caller pins its own.
/// Read actual objects even if the repository has replacement references.
pub fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    for var in LOCATION_VARS {
        cmd.env_remove(var);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1");
    cmd
}

/// Candidate global configuration files, including paths that may appear later.
pub fn global_config_paths(
    home: impl FnOnce() -> Option<PathBuf>,
    include_attributes: bool,
) -> Vec<PathBuf> {
    if let Some(global) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if global.is_empty() {
            return Vec::new();
        }
        return vec![PathBuf::from(global)];
    }
    let mut paths = Vec::new();
    let home = home();
    if let Some(h) = &home {
        paths.push(h.join(".gitconfig"));
    }
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".config")));
    if let Some(xdg) = xdg {
        paths.push(xdg.join("git").join("config"));
        if include_attributes {
            paths.push(xdg.join("git").join("attributes"));
        }
    }
    paths
}

/// A full object id, as opposed to a name that may point somewhere else later.
pub fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Normalize a git config key: lowercase section and variable name, keeping
/// any subsection case-sensitive (matching `git config --get-regexp`).
pub fn normalize_config_key(key: &str) -> String {
    let Some((section, rest)) = key.split_once('.') else {
        return key.to_ascii_lowercase();
    };
    match rest.rsplit_once('.') {
        Some((sub, var)) => format!(
            "{}.{sub}.{}",
            section.to_ascii_lowercase(),
            var.to_ascii_lowercase()
        ),
        None => format!(
            "{}.{}",
            section.to_ascii_lowercase(),
            rest.to_ascii_lowercase()
        ),
    }
}

/// 一条带作用域与来源的 git 配置项（来自 `git config --includes --show-scope --show-origin --null --list`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOriginEntry {
    /// 作用域标签：`system` / `global` / `local` / `worktree` / `command` / `submodule` 等。
    pub scope: String,
    /// 来源标签：通常为 `file:<path>`、`command line:`、`blob:<oid>` 等。
    pub origin: String,
    /// 完整键名（节名与变量名小写，子节名保持原大小写，如 `aigit-agent.host.demo.path`）。
    pub key: String,
    /// 配置值（UTF-8 有损视图，无值布尔键为空字符串，保留多行值）。
    pub value: String,
    /// 配置值的原始字节（供需要严格校验 UTF-8 路径的调用方使用）。
    pub raw_value: Vec<u8>,
}

impl ConfigOriginEntry {
    /// 若来源是磁盘文件（`file:<path>`），返回该文件路径。
    pub fn file_path(&self) -> Option<PathBuf> {
        self.origin.strip_prefix("file:").map(PathBuf::from)
    }

    /// 若配置值原始字节本身是有效 UTF-8，返回其切片；非 UTF-8 返回 `None`。
    pub fn value_utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.raw_value).ok()
    }
}

/// 按 `\x1e` 切分 `git log --format=...%x1e` 输出并去掉每条前导换行与空记录。
pub fn split_log_records(raw: &str) -> impl Iterator<Item = &str> {
    raw.split('\x1e')
        .map(|rec| rec.trim_start_matches(['\n', '\r']))
        .filter(|rec| !rec.is_empty())
}
