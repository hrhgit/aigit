//! 管理公共配置 `aigit.generated`（被忽略、由程序生成、删整个目录时可跟着删的路径）。
//!
//! `aigit-setup` 装项目级宿主 hook 时把对应路径写进本地 `aigit.generated`，并把**自己新加的**
//! 条目记在 `aigit-setup.generated` 里；`--remove` 时只撤自己加过的那几条，不动用户或别的工具写的。

use crate::config::Plugin;
use crate::hosts::{Host, HostReport};
use crate::owned;
use crate::repo::RepoContext;
use crate::{Result, err};
use aigit_plugin_kit::git::Git;
use serde::Serialize;
use std::path::PathBuf;

/// 公共约定配置键：被忽略、由程序生成、删整个工作目录时可一并删除的路径。
pub const KEY_GENERATED: &str = "aigit.generated";
/// `aigit-setup` 内部记录：哪些 `aigit.generated` 条目是由 `aigit-setup` 自己写入的。
pub const KEY_SETUP_GENERATED: &str = "aigit-setup.generated";

/// `aigit.generated` 的只读检查结果（供 `setup` / `--dry-run` / `--remove` 使用）。
#[derive(Debug, Clone)]
pub struct GeneratedInspection {
    /// 期望存在于 `aigit.generated` 中的条目。
    pub desired: Vec<String>,
    /// 尚未出现在 `aigit.generated` 中的条目。
    pub missing: Vec<String>,
    /// 目前记在 `aigit-setup.generated` 里、由 `aigit-setup` 自己写入过的条目。
    pub managed: Vec<String>,
    /// 所有期望条目是否均已存在。
    pub up_to_date: bool,
}

/// `--check` 对 `aigit.generated` 的只读核查结果（固定 JSON 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct GeneratedCheck {
    pub ok: bool,
    pub expected: Vec<String>,
    pub missing: Vec<String>,
}

/// 比较两条 `.gitignore` 风格路径是否等价（忽略首尾空白与开头可选的 `/`）。
pub fn same_pattern(a: &str, b: &str) -> bool {
    a.trim().trim_start_matches('/') == b.trim().trim_start_matches('/')
}

/// 从已完成的宿主扫描结果算出本次 `aigit setup` 需要写进 `aigit.generated` 的条目（不再重查宿主）。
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
                .any(|insp| insp.project_installed || !insp.is_ready(false))
        } else {
            probed.single.project_installed || !probed.single.is_ready(false)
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

/// 当前 `aigit.generated` 里有、却不在 `aigit-setup.generated` 记录里的宿主路径：可能是用户写的，
/// 也可能是旧版安装在两步之间中断留下的。归属不明，本程序不撤，只报出来。
pub fn unowned_host_patterns(git: &Git) -> Result<Vec<String>> {
    let existing = git.config_all(KEY_GENERATED)?;
    let managed = managed_patterns(git)?;
    Ok(Host::ALL
        .iter()
        .filter_map(|h| h.generated_pattern())
        .filter(|pat| existing.iter().any(|e| same_pattern(e, pat)))
        .filter(|pat| !managed.iter().any(|m| same_pattern(m, pat)))
        .map(str::to_string)
        .collect())
}

/// 读取当前 `aigit-setup.generated` 中由本程序写入的条目。
pub fn managed_patterns(git: &Git) -> Result<Vec<String>> {
    Ok(git
        .config_local_all(KEY_SETUP_GENERATED)?
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

/// 只读检查 `aigit.generated` 是否已涵盖 `desired`。
pub fn inspect(git: &Git, desired: &[String]) -> Result<GeneratedInspection> {
    let existing = git.config_all(KEY_GENERATED)?;
    let managed = managed_patterns(git)?;
    let missing: Vec<String> = desired
        .iter()
        .filter(|pat| !existing.iter().any(|e| same_pattern(e, pat)))
        .cloned()
        .collect();
    let up_to_date = missing.is_empty();
    Ok(GeneratedInspection {
        desired: desired.to_vec(),
        missing,
        managed,
        up_to_date,
    })
}

/// 幂等补齐 `aigit.generated`：只追加缺失的条目，并只把本次新加的条目记入 `aigit-setup.generated`。
/// 之前已由用户或其他工具写进 `aigit.generated` 的条目不会重复写入，也不会记为自己托管。
pub fn apply(git: &Git, desired: &[String]) -> Result<bool> {
    let insp = inspect(git, desired)?;
    if insp.missing.is_empty() {
        return Ok(false);
    }
    let mut managed = insp.managed;
    let mut changed = false;
    for pat in &insp.missing {
        // 先记下“这条是本程序加的”，再加进公共配置：中间中断时重跑能补上，卸载也认得出。
        if !managed.iter().any(|m| m == pat) {
            git.checked(&["config", "--local", "--add", KEY_SETUP_GENERATED, pat])?;
            managed.push(pat.clone());
        }
        git.checked(&["config", "--local", "--add", KEY_GENERATED, pat])?;
        changed = true;
    }
    Ok(changed)
}

/// 只撤掉 `aigit-setup` 自己写进 `aigit.generated` 的条目，保留用户或其他工具加的。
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

/// 供 `--check` 核查：给定的期望条目是否全在 `aigit.generated` 里。
pub fn check(git: Option<&Git>, expected: &[String]) -> Result<Option<GeneratedCheck>> {
    if expected.is_empty() {
        return Ok(None);
    }
    let existing = match git {
        Some(g) => g.config_all(KEY_GENERATED)?,
        None => Vec::new(),
    };
    let missing: Vec<String> = expected
        .iter()
        .filter(|pat| !existing.iter().any(|e| same_pattern(e, pat)))
        .cloned()
        .collect();
    Ok(Some(GeneratedCheck {
        ok: missing.is_empty(),
        expected: expected.to_vec(),
        missing,
    }))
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
    fn apply_remove_and_check_preserve_user_entries() {
        let tmp = TmpRepo::new("basic");
        let g = Git::discover(&tmp.0, false).unwrap();

        // 用户预先配置了一条自定义生成物和一条与 claude 相同的条目。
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

        let desired = vec![
            ".claude/settings.json".to_string(),
            ".agents/plugins/aigit-agent/".to_string(),
        ];
        // 只应新加 .agents/plugins/aigit-agent/，并只把它记入 aigit-setup.generated。
        assert!(apply(&g, &desired).unwrap());
        assert_eq!(
            g.config_local_all(KEY_GENERATED).unwrap(),
            vec![
                "custom.gen",
                ".claude/settings.json",
                ".agents/plugins/aigit-agent/",
            ]
        );
        assert_eq!(
            managed_patterns(&g).unwrap(),
            vec![".agents/plugins/aigit-agent/"]
        );

        // 幂等重跑无改动。
        assert!(!apply(&g, &desired).unwrap());

        // --check 通过。
        let chk = check(Some(&g), &desired).unwrap().unwrap();
        assert!(chk.ok);
        assert!(chk.missing.is_empty());

        // remove 只撤自己加的 .agents/plugins/aigit-agent/，用户原来的两条完整保留。
        assert!(remove(&g).unwrap());
        assert_eq!(
            g.config_local_all(KEY_GENERATED).unwrap(),
            vec!["custom.gen", ".claude/settings.json"]
        );
        assert!(managed_patterns(&g).unwrap().is_empty());
        assert!(!remove(&g).unwrap());

        // 撤完后再 check 发现缺失 .agents/plugins/aigit-agent/。
        let chk2 = check(Some(&g), &desired).unwrap().unwrap();
        assert!(!chk2.ok);
        assert_eq!(chk2.missing, vec![".agents/plugins/aigit-agent/"]);
    }
}
