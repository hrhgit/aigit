//! 宿主汇总一行总结与 `aigit-test` 未配测试命令的提示（`setup` 与 `--check` 共用）。

use crate::hosts::{self, Host};
use crate::platform;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 四家宿主接入情况的结构化汇总（JSON 固定字段，只加不改）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct HostSummary {
    pub connected: Vec<String>,
    pub incomplete: Vec<String>,
    pub needs_global: Vec<String>,
    pub not_found: Vec<String>,
    pub codex_needs_trust: bool,
}

/// 按当前磁盘上的实际状态汇总四家宿主（供 `setup` 结束与 `--check` 共用）。
pub fn summarize_hosts(workdirs: &[PathBuf], dsh_profiles: &[String], global: bool) -> HostSummary {
    let mut summary = HostSummary::default();
    for host in Host::ALL {
        let name = host.as_str().to_string();
        if platform::find_program(host.as_str()).is_none() {
            summary.not_found.push(name);
            continue;
        }
        if !global && !host.supports_project() {
            let insp =
                hosts::inspect_one(host, workdirs.first().map(PathBuf::as_path), dsh_profiles);
            if insp.is_some_and(|i| i.global_installed && !i.global_disabled) {
                if host == Host::Codex {
                    summary.codex_needs_trust = true;
                }
                summary.connected.push(name);
            } else {
                summary.needs_global.push(name);
            }
            continue;
        }
        if global {
            let insp =
                hosts::inspect_one(host, workdirs.first().map(PathBuf::as_path), dsh_profiles);
            if insp.is_some_and(|i| i.global_installed && !i.global_disabled) {
                if host == Host::Codex {
                    summary.codex_needs_trust = true;
                }
                summary.connected.push(name);
            } else {
                summary.incomplete.push(name);
            }
            continue;
        }
        // 支持项目级的宿主（claude、agy），逐个目录检查是否都已就绪。
        if workdirs.is_empty() {
            let insp = hosts::inspect_one(host, None, dsh_profiles);
            if insp.is_some_and(|i| i.global_installed && !i.global_disabled) {
                summary.connected.push(name);
            } else {
                summary.incomplete.push(name);
            }
        } else {
            let all_ready = workdirs.iter().all(|dir| {
                hosts::inspect_one(host, Some(dir.as_path()), dsh_profiles)
                    .is_some_and(|i| i.is_ready(false))
            });
            if all_ready {
                summary.connected.push(name);
            } else {
                summary.incomplete.push(name);
            }
        }
    }
    summary
}

/// 渲染成一行简洁中文宿主汇总（接上了哪几家、哪几家未接全、哪几家要 `--global`、哪几家本机没有；
/// Codex 装完说明需在 `/hooks` 里手动信任）。
pub fn format_host_summary(s: &HostSummary) -> String {
    let mut parts = Vec::new();
    let conn = if s.connected.is_empty() {
        "无".to_string()
    } else {
        s.connected.join("、")
    };
    parts.push(format!("已接上 {conn}"));
    if !s.incomplete.is_empty() {
        parts.push(format!("未接全：{}", s.incomplete.join("、")));
    }
    if !s.needs_global.is_empty() {
        parts.push(format!("需 --global 才能接：{}", s.needs_global.join("、")));
    }
    if !s.not_found.is_empty() {
        parts.push(format!("本机未找到：{}", s.not_found.join("、")));
    }
    let mut line = format!("宿主汇总：{}", parts.join("；"));
    if s.codex_needs_trust {
        line.push_str("（codex 装完还需在 /hooks 里手动信任）");
    }
    line
}

/// 装了 `aigit-test` 但仓库尚未配 `aigit-test.cmd`（`configured == false`）时给一行提示，不算失败。
pub fn unconfigured_test_notice(
    test_status: Option<&Value>,
    repo_root: Option<&Path>,
) -> Option<String> {
    let st = test_status?;
    if st["ok"] != true || st["installed"] != true || st["configured"] != false {
        return None;
    }
    if let Some(suggested) = detect_test_framework(repo_root) {
        Some(format!(
            "落地后不会跑测试，要跑就配 git config aigit-test.cmd '{suggested}'（或自定义命令）"
        ))
    } else {
        Some("落地后不会跑测试，要跑就配 git config aigit-test.cmd '<命令>'".into())
    }
}

/// 仅作提示建议：看仓库根目录有没有常见测试框架的配置文件（`aigit-test` 本身不自动运行它们）。
fn detect_test_framework(repo_root: Option<&Path>) -> Option<&'static str> {
    let root = repo_root?;
    if root.join("Cargo.toml").is_file() {
        return Some("cargo test");
    }
    if root.join("go.mod").is_file() {
        return Some("go test ./...");
    }
    if root.join("pyproject.toml").is_file() || root.join("pytest.ini").is_file() {
        return Some("pytest");
    }
    if let Ok(text) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && let Some(script) = val["scripts"]["test"].as_str()
        && !script.trim().is_empty()
        && !script.contains("no test specified")
    {
        return Some("npm test");
    }
    None
}
