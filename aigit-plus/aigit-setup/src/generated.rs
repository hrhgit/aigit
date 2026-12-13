//! 只读检查历史配置 `aigit-setup.generated` 与公共配置 `aigit.generated` 中的宿主路径，以及路径计划复用。
//!
//! `aigit-setup` **不再**往公共配置 `aigit.generated` 自动添加宿主配置路径（`.claude/settings.json`、
//! `.agents/plugins/aigit-agent/`），改由各工作目录自己的生成物清单（`aigit-generated.json`）交给
//! `aigit-disk` 独立识别。
//!
//! 对仓库里已有的配置：
//! - 遇到旧版遗留键 `aigit-setup.generated` 时只报告并原样保留，不再自动迁移或清除；
//! - 普通用户登记的 `aigit.generated` 条目（含自定义路径与用户自行登记的宿主路径）绝不删除，
//!   也不当作旧状态报错；其中覆盖项目级宿主路径的条目仅作非阻塞提示（`aigit-disk` 仍按清单作证保护）。

use crate::Result;
use crate::config::Plugin;
use crate::hosts::{Host, HostReport};
use crate::owned;
use crate::repo::RepoContext;
use crate::steps::{StepRecord, StepStatus};
use aigit_plugin_kit::git::Git;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;

/// 公共约定配置键：被忽略、由程序生成、删整个工作目录时可一并删除的路径。
pub const KEY_GENERATED: &str = "aigit.generated";
/// `aigit-setup` 历史遗留键：旧版曾记录自己写入 `aigit.generated` 的条目（新版只报告并保留，不再迁移或清除）。
pub const KEY_SETUP_GENERATED: &str = "aigit-setup.generated";

/// `aigit-setup.generated` 与 `aigit.generated` 宿主路径的只读检查结果（供 `setup` / `--dry-run` / `--remove` / `--check` 共用）。
#[derive(Debug, Clone)]
pub struct GeneratedInspection {
    /// 留在本地 `aigit-setup.generated` 里的旧版遗留条目（只报告并保留，不自动迁移或清除）。
    pub managed: Vec<String>,
    /// 未记在 `aigit-setup.generated` 里、但留在 `aigit.generated` 中且覆盖项目级宿主路径的条目（保留并仅作提示）。
    pub unowned: Vec<String>,
}

/// `--check` 对 `aigit.generated` 的只读核查结果（固定 JSON 字段，只加不改）。
#[derive(Debug, Clone, Serialize)]
pub struct GeneratedCheck {
    pub ok: bool,
    pub expected: Vec<String>,
    pub missing: Vec<String>,
    /// 留在本地 `aigit-setup.generated` 里的旧版遗留条目（只报告并保留，不自动迁移或清除）。
    pub legacy_managed: Vec<String>,
    /// 未记在 `aigit-setup.generated` 里、但留在 `aigit.generated` 中且覆盖项目级宿主路径的条目（保留并仅作提示）。
    pub unowned: Vec<String>,
}

/// 比较两条 `.gitignore` 风格路径是否等价（忽略首尾空白与开头可选的 `/`）。
pub fn same_pattern(a: &str, b: &str) -> bool {
    a.trim().trim_start_matches('/') == b.trim().trim_start_matches('/')
}

/// 从已完成的宿主扫描结果算出项目级宿主生成物路径（不再重查宿主）。
pub fn desired_patterns_from_scan(
    ctx: &RepoContext,
    plugins: &[Plugin],
    scan: &[HostReport],
    global: bool,
) -> Vec<String> {
    if global || ctx.bare || !plugins.contains(&Plugin::Agent) {
        return Vec::new();
    }
    project_patterns_in_scan(scan)
}

/// 扫描里已装项目级、或还要装项目级宿主 hook 的宿主生成物路径。
pub fn project_patterns_in_scan(scan: &[HostReport]) -> Vec<String> {
    let mut out = Vec::new();
    for report in scan {
        let Some(pat) = report.host.generated_pattern() else {
            continue;
        };
        let Some(probed) = &report.probe else {
            continue;
        };
        let needs_project = if !probed.per_dir.is_empty() {
            probed
                .per_dir
                .iter()
                .any(|insp| insp.project_installed || insp.skip_install(false).is_none())
        } else {
            probed.single.project_installed || probed.single.skip_install(false).is_none()
        };
        if needs_project && !out.iter().any(|p: &String| same_pattern(p, pat)) {
            out.push(pat.to_string());
        }
    }
    out
}

/// 往路径计划里并进盘上还留着生成物的宿主（不论宿主程序在不在）。
pub fn add_hosts_on_disk(roots: &mut Vec<String>, workdirs: &[PathBuf]) {
    for dir in workdirs {
        for host in owned::hosts_on_disk(dir) {
            if let Some(pat) = host.generated_pattern()
                && !roots.iter().any(|p| same_pattern(p, pat))
            {
                roots.push(pat.to_string());
            }
        }
    }
}

/// 本次的路径计划：要装、已装或盘上还留着项目级生成物的宿主路径（`info/exclude` 块据此只写这些）。
/// 安装、重跑与预演共用；未装的宿主不出现在这里。
pub fn project_roots(
    ctx: &RepoContext,
    plugins: &[Plugin],
    scan: &[HostReport],
    workdirs: &[PathBuf],
) -> Vec<String> {
    let mut out = desired_patterns_from_scan(ctx, plugins, scan, false);
    if !ctx.bare && plugins.contains(&Plugin::Agent) {
        add_hosts_on_disk(&mut out, workdirs);
    }
    out
}

/// 读取当前本地 `aigit-setup.generated` 中遗留的条目（去重、保序）。
pub fn managed_patterns(git: &Git) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for raw in git.config_local_all(KEY_SETUP_GENERATED)? {
        let s = raw.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    Ok(out)
}

/// 排除本地已记在 `aigit-setup.generated` 的同名项后，`aigit.generated` 里覆盖项目级宿主路径的条目：
/// 保留且不当作旧状态报错，仅作非阻塞提示（`aigit-disk` 回收这些路径时仍要求目录生成物清单作证）。
pub fn unowned_host_patterns(git: &Git) -> Result<Vec<String>> {
    let all = git.config_all(KEY_GENERATED)?;
    let local = git.config_local_all(KEY_GENERATED)?;
    let managed = managed_patterns(git)?;
    let mut local_legacy: HashMap<&str, usize> = HashMap::new();
    for entry in &local {
        if managed.iter().any(|m| m == entry.trim()) {
            *local_legacy.entry(entry.as_str()).or_insert(0) += 1;
        }
    }
    let mut out = Vec::new();
    for entry in &all {
        if let Some(cnt) = local_legacy.get_mut(entry.as_str())
            && *cnt > 0
        {
            *cnt -= 1;
            continue;
        }
        let trimmed = entry.trim();
        if overlaps_host_pattern(trimmed) && !out.iter().any(|prev| prev == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

/// 只读检查：是否存在旧版遗留 `aigit-setup.generated`，以及 `aigit.generated` 中是否另有宿主路径。
pub fn inspect(git: &Git) -> Result<GeneratedInspection> {
    Ok(GeneratedInspection {
        managed: managed_patterns(git)?,
        unowned: unowned_host_patterns(git)?,
    })
}

/// 检测到旧版遗留 `aigit-setup.generated` 时的只读报告说明（只报告并保全，不自动迁移或清除）。
pub fn legacy_note(managed: &[String]) -> Option<String> {
    (!managed.is_empty()).then(|| {
        format!(
            "检测到旧版遗留配置 {KEY_SETUP_GENERATED}（{}），新版不再自动迁移或清除，已原样保留（含 {KEY_GENERATED}）；请核对本地 git 配置，确认后手动清理或改用新克隆",
            managed.join("、")
        )
    })
}

/// 对 `aigit.generated` 里包含的宿主路径给出非阻塞提示（保留不改，不当作旧状态报错）。
pub fn unowned_note(unowned: &[String]) -> Option<String> {
    (!unowned.is_empty()).then(|| {
        format!(
            "{KEY_GENERATED} 里包含宿主路径（{}），不由 setup 管理，已原样保留；aigit-disk 回收这些路径时仍要求目录生成物清单作证",
            unowned.join("、")
        )
    })
}

/// 合并旧版 `aigit-setup.generated` 与 `aigit.generated` 宿主路径的只读报告说明。
pub fn report_note(insp: &GeneratedInspection) -> Option<String> {
    match (legacy_note(&insp.managed), unowned_note(&insp.unowned)) {
        (Some(legacy), Some(unowned)) => Some(format!("{legacy}；{unowned}")),
        (Some(legacy), None) => Some(legacy),
        (None, Some(unowned)) => Some(unowned),
        (None, None) => None,
    }
}

/// 构造只读报告步骤（仅当存在旧版 `aigit-setup.generated` 或 `aigit.generated` 含宿主路径时返回 `Some`）。
/// 绝不自动迁移、写入或清除任何配置，供 `setup`、`--dry-run` 与 `--remove` 共用。
pub fn report_step_record(git: &Git) -> Result<Option<StepRecord>> {
    let insp = inspect(git)?;
    let Some(note) = report_note(&insp) else {
        return Ok(None);
    };
    let (target, command) = if !insp.managed.is_empty() {
        (
            KEY_SETUP_GENERATED,
            "检查旧版 aigit-setup.generated（只报告并保留，不自动清除）",
        )
    } else {
        (
            KEY_GENERATED,
            "检查 aigit.generated 中的宿主路径（不由 setup 管理，保留）",
        )
    };
    Ok(Some(
        StepRecord::simple(
            "generated",
            "generated_check",
            target,
            StepStatus::Skip,
            command,
        )
        .with_note(Some(note)),
    ))
}

/// `--check` 检出旧版 `aigit-setup.generated` 时的问题说明（只报告并保全）。
pub fn legacy_problem(managed: &[String]) -> String {
    format!(
        "检测到旧版遗留配置 {KEY_SETUP_GENERATED}（{}），新版不再自动迁移或清除，已原样保留；请核对本地 git 配置（{KEY_SETUP_GENERATED} 与 {KEY_GENERATED}），确认后手动清理或改用新克隆",
        managed.join("、")
    )
}

/// 供 `--check` 核查：是否留有旧版 `aigit-setup.generated`，以及 `aigit.generated` 中是否另有宿主路径。
/// `include_clean` 为真时，即使没有旧版遗留项也返回 `ok: true` 的对象（保持既有 JSON 结构）。
pub fn check(git: Option<&Git>, include_clean: bool) -> Result<Option<GeneratedCheck>> {
    let Some(g) = git else {
        return Ok(None);
    };
    let insp = inspect(g)?;
    if !include_clean && insp.managed.is_empty() && insp.unowned.is_empty() {
        return Ok(None);
    }
    Ok(Some(GeneratedCheck {
        ok: insp.managed.is_empty(),
        expected: Vec::new(),
        missing: Vec::new(),
        legacy_managed: insp.managed,
        unowned: insp.unowned,
    }))
}

fn norm_pattern(p: &str) -> &str {
    p.trim().trim_start_matches('/').trim_end_matches('/')
}

fn within(rel: &str, root: &str) -> bool {
    rel == root || (rel.starts_with(root) && rel.as_bytes().get(root.len()) == Some(&b'/'))
}

fn overlaps_host_pattern(entry: &str) -> bool {
    let e = norm_pattern(entry);
    if e.is_empty() {
        return false;
    }
    Host::ALL
        .iter()
        .filter_map(|h| h.generated_pattern())
        .any(|pat| {
            let h = norm_pattern(pat);
            within(e, h) || within(h, e)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TmpRepo(PathBuf);

    impl TmpRepo {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "aigit-setup-gen-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            assert!(
                Command::new("git")
                    .current_dir(&dir)
                    .args(["init", "-q"])
                    .status()
                    .unwrap()
                    .success()
            );
            Self(dir)
        }
    }

    impl Drop for TmpRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn report_preserves_legacy_entries_and_treats_plain_user_generated_as_clean() {
        let tmp = TmpRepo::new("report-only");
        let g = Git::discover(&tmp.0, false).unwrap();

        // 1. 仅普通用户自定义 aigit.generated：不当旧状态，也不生成步骤。
        g.checked(&["config", "--local", "--add", KEY_GENERATED, "custom.gen"])
            .unwrap();
        let plain = check(Some(&g), true).unwrap().unwrap();
        assert!(plain.ok);
        assert!(plain.legacy_managed.is_empty());
        assert!(plain.unowned.is_empty());
        assert!(report_step_record(&g).unwrap().is_none());

        // 2. 用户自行登记的宿主路径（无 aigit-setup.generated）：保留且不当旧状态（ok: true）。
        g.checked(&[
            "config",
            "--local",
            "--add",
            KEY_GENERATED,
            ".claude/settings.json",
        ])
        .unwrap();
        let user_host = check(Some(&g), true).unwrap().unwrap();
        assert!(user_host.ok);
        assert!(user_host.legacy_managed.is_empty());
        assert_eq!(user_host.unowned, vec![".claude/settings.json"]);
        let host_step = report_step_record(&g).unwrap().unwrap();
        assert_eq!(host_step.status, StepStatus::Skip);
        assert!(host_step.note.as_deref().unwrap().contains("aigit-disk"));

        // 3. 存在旧版 aigit-setup.generated：只报告并原样保留，不自动迁移或清除。
        g.checked(&[
            "config",
            "--local",
            "--add",
            KEY_GENERATED,
            ".agents/plugins/aigit-agent/",
        ])
        .unwrap();
        g.checked(&[
            "config",
            "--local",
            "--add",
            KEY_SETUP_GENERATED,
            ".agents/plugins/aigit-agent/",
        ])
        .unwrap();

        let legacy = check(Some(&g), true).unwrap().unwrap();
        assert!(!legacy.ok);
        assert!(legacy.expected.is_empty() && legacy.missing.is_empty());
        assert_eq!(legacy.legacy_managed, vec![".agents/plugins/aigit-agent/"]);
        assert_eq!(legacy.unowned, vec![".claude/settings.json"]);

        let step = report_step_record(&g).unwrap().unwrap();
        assert_eq!(step.status, StepStatus::Skip);
        let note = step.note.as_deref().unwrap();
        assert!(
            note.contains(".agents/plugins/aigit-agent/") && note.contains("不再自动迁移或清除")
        );
        assert!(note.contains(".claude/settings.json") && !note.contains("custom.gen"));
        // 核查与构造步骤绝不改写任何本地配置。
        assert_eq!(
            g.config_local_all(KEY_GENERATED).unwrap(),
            vec![
                "custom.gen",
                ".claude/settings.json",
                ".agents/plugins/aigit-agent/"
            ]
        );
        assert_eq!(
            g.config_local_all(KEY_SETUP_GENERATED).unwrap(),
            vec![".agents/plugins/aigit-agent/"]
        );
    }

    #[test]
    fn overlaps_host_pattern_detects_parent_dirs_and_ignores_unrelated() {
        assert!(overlaps_host_pattern(".claude/settings.json"));
        assert!(overlaps_host_pattern("/.claude/settings.json"));
        assert!(overlaps_host_pattern(".claude/"));
        assert!(overlaps_host_pattern(".agents/plugins/aigit-agent/"));
        assert!(overlaps_host_pattern(".agents/"));
        assert!(!overlaps_host_pattern("custom.gen"));
        assert!(!overlaps_host_pattern(".agents/skills/"));
        assert!(!overlaps_host_pattern(".claude-other/settings.json"));
    }
}
