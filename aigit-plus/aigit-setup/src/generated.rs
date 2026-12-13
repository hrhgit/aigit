//! 管理历史公共配置 `aigit.generated` 中旧版 `aigit-setup` 写入的宿主路径，以及路径计划复用。
//!
//! 新版 `aigit-setup` **不再**往公共配置 `aigit.generated` 自动添加宿主配置路径（`.claude/settings.json`、
//! `.agents/plugins/aigit-agent/`），改由各工作目录自己的生成物清单（`aigit-generated.json`）交给
//! 新版 `aigit-disk` 独立识别，避免与未升级的旧版 `aigit-disk` 混装时按公共路径误删混写配置。
//!
//! 对仓库里已有的旧配置：
//! - 记在 `aigit-setup.generated` 里、可证明由本程序写入的条目，在 `setup`、`dir_connected` 和 `--remove` 时撤回；
//! - 用户自己登记的其它条目，以及没记在 `aigit-setup.generated` 里、不能证明产权的宿主条目一律保留，
//!   对后者明确提示风险（混用未升级的旧版 `aigit-disk` 仍可能按路径误删）。

use crate::config::Plugin;
use crate::hosts::{Host, HostReport};
use crate::owned;
use crate::repo::RepoContext;
use crate::{Result, err};
use aigit_plugin_kit::git::Git;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;

/// 公共约定配置键：被忽略、由程序生成、删整个工作目录时可一并删除的路径。
pub const KEY_GENERATED: &str = "aigit.generated";
/// `aigit-setup` 历史内部记录：哪些 `aigit.generated` 条目曾由 `aigit-setup` 自己写入。
pub const KEY_SETUP_GENERATED: &str = "aigit-setup.generated";

/// `aigit.generated` 旧条目清理的只读检查结果（供 `setup` / `--dry-run` / `--remove` / `--check` 共用）。
#[derive(Debug, Clone)]
pub struct GeneratedInspection {
    /// 目前记在 `aigit-setup.generated` 里、可证明由本程序写入、应撤回的条目。
    pub managed: Vec<String>,
    /// 撤回 `managed` 后仍留在 `aigit.generated` 里、不能证明由本程序写入的宿主路径（保留并提示风险）。
    pub unowned: Vec<String>,
}

/// `--check` 对 `aigit.generated` 的只读核查结果（固定 JSON 字段，只加不改）。
#[derive(Debug, Clone, Serialize)]
pub struct GeneratedCheck {
    pub ok: bool,
    pub expected: Vec<String>,
    pub missing: Vec<String>,
    /// 仍记在 `aigit-setup.generated` 里、可证明由旧版 setup 写入并应撤回的条目。
    pub legacy_managed: Vec<String>,
    /// 撤回 `legacy_managed` 后仍留在 `aigit.generated` 里、不能证明产权的宿主路径（保留并提示风险）。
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

/// 读取当前 `aigit-setup.generated` 中由本程序写入的条目（去重、保序）。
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

/// 撤回本地 `aigit-setup.generated` 记过的条目后，仍会留在 `aigit.generated` 里且覆盖项目级宿主路径的条目：
/// 可能是用户显式登记（本地或全局配置），也可能是旧版安装在两步之间中断留下的。归属不明，本程序不撤，只提示风险。
pub fn unowned_host_patterns(git: &Git) -> Result<Vec<String>> {
    let all = git.config_all(KEY_GENERATED)?;
    let local = git.config_local_all(KEY_GENERATED)?;
    let managed = managed_patterns(git)?;
    let mut local_removed: HashMap<&str, usize> = HashMap::new();
    for entry in &local {
        if managed.iter().any(|m| m == entry) {
            *local_removed.entry(entry.as_str()).or_insert(0) += 1;
        }
    }
    let mut out = Vec::new();
    for entry in &all {
        if let Some(cnt) = local_removed.get_mut(entry.as_str())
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

/// 只读检查：哪些旧条目可证明由本程序写入并应撤回，以及撤回后还有哪些归属不明的宿主条目。
pub fn inspect(git: &Git) -> Result<GeneratedInspection> {
    Ok(GeneratedInspection {
        managed: managed_patterns(git)?,
        unowned: unowned_host_patterns(git)?,
    })
}

/// 对归属不明而保留在 `aigit.generated` 里的宿主路径给出统一风险提示（不假称旧版程序已被限制）。
pub fn unowned_note(unowned: &[String]) -> Option<String> {
    (!unowned.is_empty()).then(|| {
        format!(
            "aigit.generated 里仍有不能证明由本程序写入的宿主路径（{}），归属不明，保留不撤；若混用未升级的旧版 aigit-disk，旧版仍可能按路径删掉被忽略的混写配置（如不再需要可手动用 git config --unset-all aigit.generated 撤掉）",
            unowned.join("、")
        )
    })
}

/// `--check` 检出旧版 setup 写入的 `aigit.generated` 条目时的问题说明。
pub fn legacy_problem(managed: &[String]) -> String {
    format!(
        "aigit.generated 仍有旧版 setup 写入的宿主路径：{}（若混用旧版 aigit-disk 可能按路径误删混写配置；运行 aigit setup 撤回）",
        managed.join("、")
    )
}

/// 只撤掉 `aigit-setup.generated` 证明由本程序写进 `aigit.generated` 的条目，保留用户或其他工具加的。
pub fn remove(git: &Git) -> Result<bool> {
    let managed = managed_patterns(git)?;
    if managed.is_empty() {
        return Ok(false);
    }
    let mut changed = false;
    for pat in &managed {
        let out = git.run(&[
            "config",
            "--local",
            "--unset-all",
            "--fixed-value",
            KEY_GENERATED,
            pat,
        ])?;
        match out.code {
            0 => changed = true,
            5 => {}
            _ => {
                return err(
                    "git",
                    format!("从 {KEY_GENERATED} 撤掉 {pat} 失败：{}", out.stderr.trim()),
                );
            }
        }
    }
    if git.unset_local_config(KEY_SETUP_GENERATED)? {
        changed = true;
    }
    Ok(changed)
}

/// 供 `--check` 核查：是否还有旧版 `aigit-setup.generated` 待撤回，以及是否留有归属不明的宿主条目。
/// `include_clean` 为真时，即使没有待清理和归属不明项也返回 `ok: true` 的对象（保持既有 JSON 结构）。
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
    fn remove_withdraws_only_proven_legacy_entries_and_reports_unowned_host_entries() {
        let tmp = TmpRepo::new("withdraw");
        let g = Git::discover(&tmp.0, false).unwrap();

        // 用户自定义项、用户显式登记的 claude 项、旧版 setup 可证明写入的 agy 项。
        g.checked(&["config", "--local", "--add", KEY_GENERATED, "custom.gen"])
            .unwrap();
        g.checked(&[
            "config",
            "--local",
            "--add",
            KEY_GENERATED,
            ".claude/settings.json",
        ])
        .unwrap();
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

        let before = check(Some(&g), true).unwrap().unwrap();
        assert!(!before.ok);
        assert!(before.expected.is_empty() && before.missing.is_empty());
        assert_eq!(before.legacy_managed, vec![".agents/plugins/aigit-agent/"]);
        assert_eq!(before.unowned, vec![".claude/settings.json"]);

        // remove 只撤可证明写入的 .agents/plugins/aigit-agent/，保留 custom.gen 和归属不明的 claude 项。
        assert!(remove(&g).unwrap());
        assert_eq!(
            g.config_local_all(KEY_GENERATED).unwrap(),
            vec!["custom.gen", ".claude/settings.json"]
        );
        assert!(managed_patterns(&g).unwrap().is_empty());
        assert!(!remove(&g).unwrap());

        let after = check(Some(&g), true).unwrap().unwrap();
        assert!(after.ok);
        assert!(after.legacy_managed.is_empty());
        assert_eq!(after.unowned, vec![".claude/settings.json"]);
        assert!(
            unowned_note(&after.unowned)
                .unwrap()
                .contains("旧版 aigit-disk")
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
