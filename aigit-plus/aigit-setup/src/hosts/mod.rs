//! 宿主适配器复用的公共配置、命令与路径能力。

pub mod claude;

pub use aigit_host_kit::Bundled as Host;

use crate::{Error, Result};
use aigit_plugin_kit::{aigit, git};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A host adapter's proof that a generated file still belongs to its package.
/// The generic manifest code calls this only after the manifest digest matches.
pub type SourceChecker = fn(&Path, &str, &[u8]) -> bool;

pub fn source_checker(host: Host) -> Option<SourceChecker> {
    match host {
        Host::Claude => Some(claude::source_matches),
        _ => None,
    }
}

/// Find the source proof for a generated path without teaching the manifest
/// code about individual host layouts.
pub fn source_checker_for_path(rel: &str) -> Option<SourceChecker> {
    Host::ALL.into_iter().find_map(|host| {
        let pattern = host.generated_pattern()?.trim_end_matches('/');
        let matches = rel == pattern || rel.starts_with(&format!("{pattern}/"));
        matches.then(|| source_checker(host)).flatten()
    })
}

/// 已有配置限制安装。来源不明时还要阻止卸载。
#[derive(Debug, Clone, Copy)]
pub struct Protection {
    pub includes_global: bool,
    pub block_removal: bool,
    pub problem: &'static str,
    pub hint: &'static str,
}

/// Claude 适配器使用的公共宿主状态。
#[derive(Debug, Clone)]
pub struct HostInspection {
    pub host: Host,
    pub program: PathBuf,
    pub package: Option<PathBuf>,
    pub searched_packages: Vec<PathBuf>,
    pub project_installed: bool,
    pub project_outdated: bool,
    pub protection: Option<Protection>,
    pub local_installed: bool,
    pub global_installed: bool,
    pub global_disabled: bool,
    pub affects_project: Vec<String>,
    pub affects_global: Vec<String>,
    pub note: Option<String>,
}

impl HostInspection {
    pub fn protected(&self, global: bool) -> Option<Protection> {
        self.protection.filter(|p| !global || p.includes_global)
    }

    /// 目标作用域下是否已装好（且无过期文件）。
    pub fn is_ready(&self, global: bool) -> bool {
        self.active_scope(global).is_some() && (global || !self.project_outdated)
    }

    /// 供检查报告使用的实际作用域。
    pub fn active_scope(&self, global: bool) -> Option<&'static str> {
        if self.protected(global).is_some() {
            return None;
        }
        if !global && self.host.supports_project() {
            if self.local_installed {
                return Some("local");
            }
            if self.project_installed {
                return Some("project");
            }
        }
        (self.global_installed && !self.global_disabled).then_some("global")
    }

    pub fn affects(&self, global: bool) -> Vec<String> {
        if global || !self.host.supports_project() {
            self.affects_global.clone()
        } else {
            self.affects_project.clone()
        }
    }
}

/// 批量计算与 `dirs` 一一对应的简短标签（O(N)）。
pub fn dir_labels(dirs: &[PathBuf]) -> Vec<String> {
    let mut counts: std::collections::HashMap<String, usize> =
        std::collections::HashMap::with_capacity(dirs.len());
    for dir in dirs {
        if let Some(name) = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
        {
            *counts.entry(name).or_insert(0) += 1;
        }
    }
    dirs.iter()
        .map(|dir| {
            if let Some(name) = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                && counts.get(&name).copied().unwrap_or(0) <= 1
            {
                return name;
            }
            dir.display().to_string()
        })
        .collect()
}

/// 一条宿主子命令的输出。
pub struct HostOut {
    pub success: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// 运行宿主命令：清掉 git 定位变量与 aigit hook 上下文变量，防止带偏宿主进程。
pub fn run_host_cmd(program: &Path, cwd: &Path, args: &[&str]) -> Result<HostOut> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in git::LOCATION_VARS {
        cmd.env_remove(var);
    }
    for var in aigit::HOOK_ENV_VARS {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| Error::new("host_exec", format!("无法运行 {}：{e}", program.display())))?;
    Ok(HostOut {
        success: out.status.success(),
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// 从失败的宿主命令输出里提取可读原因。
pub fn format_host_failure(host: &str, action: &str, out: &HostOut) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(out.stdout.trim())
        && let Some(msg) = v["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .filter(|s| !s.trim().is_empty())
    {
        return format!("{host} {action} 失败：{}", msg.trim());
    }
    let stderr = out.stderr.trim();
    if !stderr.is_empty() {
        return format!("{host} {action} 失败：{stderr}");
    }
    let stdout = out.stdout.trim();
    if !stdout.is_empty() {
        return format!("{host} {action} 失败：{stdout}");
    }
    format!("{host} {action} 失败（退出码 {}）", out.code)
}
