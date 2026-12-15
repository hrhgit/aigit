//! 清理历史遗留键 `aigit-setup.generated`、只读提示 `aigit.generated` 中的宿主路径，以及路径计划复用。
//!
//! `aigit-setup` 不再往公共配置 `aigit.generated` 写入宿主路径（改由各工作目录的 `aigit-generated.json`
//! 交给 `aigit-disk` 识别）：
//! - 旧版 `aigit-setup` 留下的本地键 `aigit-setup.generated` 会在 `aigit setup` / `aigit setup --remove`
//!   时自动清除（绝不删改 `aigit.generated`），也不再让 `--check` 永久报错；
//! - 用户自己在 `aigit.generated` 里记的所有条目（含宿主路径）原样保留，仅对宿主路径作非阻塞提示。

use crate::Result;
use crate::hosts::Host;
use crate::owned;
use crate::steps::{StepRecord, StepStatus};
use aigit_plugin_kit::git::Git;
use serde::Serialize;
use std::path::PathBuf;

/// 公共约定配置键：被忽略、由程序生成、删整个工作目录时可一并删除的路径。
pub const KEY_GENERATED: &str = "aigit.generated";
/// `aigit-setup` 历史遗留键：旧版曾用来记录自己写过的条目；新版自动清除该键且不碰 `aigit.generated`。
pub const KEY_SETUP_GENERATED: &str = "aigit-setup.generated";

/// `aigit-setup.generated` 与 `aigit.generated` 宿主路径的检查结果。
#[derive(Debug, Clone)]
pub struct GeneratedInspection {
    /// 本地 `aigit-setup.generated` 里的旧版遗留条目。
    pub managed: Vec<String>,
    /// `aigit.generated` 中覆盖项目级宿主路径的条目（保留并仅作非阻塞提示）。
    pub unowned: Vec<String>,
}

/// `--check` 对 `aigit.generated` 的只读核查结果（固定 JSON 字段，只加不改）。
#[derive(Debug, Clone, Serialize)]
pub struct GeneratedCheck {
    pub ok: bool,
    pub expected: Vec<String>,
    pub missing: Vec<String>,
    /// 留在本地 `aigit-setup.generated` 里的旧版遗留条目。
    pub legacy_managed: Vec<String>,
    /// 留在 `aigit.generated` 中且覆盖项目级宿主路径的条目（保留并仅作提示）。
    pub unowned: Vec<String>,
}

/// 比较两条 `.gitignore` 风格路径是否等价（忽略首尾空白与开头可选的 `/`）。
pub fn same_pattern(a: &str, b: &str) -> bool {
    a.trim().trim_start_matches('/') == b.trim().trim_start_matches('/')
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

/// setup 核对盘上已有的项目路径。新增路径由适配器在写入前加入忽略规则。
pub fn project_roots(workdirs: &[PathBuf]) -> Vec<String> {
    let mut roots = Vec::new();
    add_hosts_on_disk(&mut roots, workdirs);
    roots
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

/// `aigit.generated` 里覆盖项目级宿主路径的条目（保留不改，仅作非阻塞提示）。
pub fn unowned_host_patterns(git: &Git) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in git.config_all(KEY_GENERATED)? {
        let trimmed = entry.trim();
        if overlaps_host_pattern(trimmed) && !out.iter().any(|prev| prev == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

/// 只读检查本地 `aigit-setup.generated` 与 `aigit.generated` 宿主路径。
pub fn inspect(git: &Git) -> Result<GeneratedInspection> {
    Ok(GeneratedInspection {
        managed: managed_patterns(git)?,
        unowned: unowned_host_patterns(git)?,
    })
}

/// 清除本仓库遗留的 `aigit-setup.generated` 键（绝不改动 `aigit.generated`）。
pub fn clear_legacy_managed(git: &Git) -> Result<bool> {
    git.unset_local_config(KEY_SETUP_GENERATED)
}

/// 旧版 `aigit-setup.generated` 的非阻塞提示（给出确切清理命令，不碰 `aigit.generated`）。
pub fn legacy_notice(managed: &[String]) -> Option<String> {
    (!managed.is_empty()).then(|| {
        format!(
            "检测到旧版遗留配置 {KEY_SETUP_GENERATED}（{}），运行 aigit setup 或 git config --local --unset-all {KEY_SETUP_GENERATED} 可自动清理（不影响 {KEY_GENERATED}）",
            managed.join("、")
        )
    })
}

/// 对 `aigit.generated` 里包含的宿主路径给出非阻塞提示（保留不改）。
pub fn unowned_note(unowned: &[String]) -> Option<String> {
    (!unowned.is_empty()).then(|| {
        format!(
            "{KEY_GENERATED} 里包含宿主路径（{}），不由 setup 管理，已原样保留；aigit-disk 回收这些路径时仍要求目录生成物清单作证",
            unowned.join("、")
        )
    })
}

/// 构造 `generated` 步骤：有本地 `aigit-setup.generated` 时计划自动清理（不动 `aigit.generated`），
/// 否则仅当 `aigit.generated` 含宿主路径时出只读跳过提示。返回 `(StepRecord, will_clear_legacy)`。
pub fn step_record(git: &Git) -> Result<Option<(StepRecord, bool)>> {
    let insp = inspect(git)?;
    if !insp.managed.is_empty() {
        let mut note = format!(
            "自动清理旧版遗留键 {KEY_SETUP_GENERATED}（{}），{KEY_GENERATED} 原样保留",
            insp.managed.join("、")
        );
        if let Some(extra) = unowned_note(&insp.unowned) {
            note.push('；');
            note.push_str(&extra);
        }
        let rec = StepRecord::simple(
            "generated",
            "generated_cleanup",
            KEY_SETUP_GENERATED,
            StepStatus::Planned,
            format!("git config --local --unset-all {KEY_SETUP_GENERATED}"),
        )
        .with_affects(vec![format!(".git/config ({KEY_SETUP_GENERATED})")])
        .with_note(Some(note));
        return Ok(Some((rec, true)));
    }
    let Some(note) = unowned_note(&insp.unowned) else {
        return Ok(None);
    };
    let rec = StepRecord::simple(
        "generated",
        "generated_check",
        KEY_GENERATED,
        StepStatus::Skip,
        "检查 aigit.generated 中的宿主路径（不由 setup 管理，保留）",
    )
    .with_note(Some(note));
    Ok(Some((rec, false)))
}

/// 供 `--check` 核查：旧版 `aigit-setup.generated` 仅记在 `legacy_managed` 并出提示，不再令 `--check` 报错。
pub fn check(git: Option<&Git>, include_clean: bool) -> Result<Option<GeneratedCheck>> {
    let Some(g) = git else {
        return Ok(None);
    };
    let insp = inspect(g)?;
    if !include_clean && insp.managed.is_empty() && insp.unowned.is_empty() {
        return Ok(None);
    }
    Ok(Some(GeneratedCheck {
        ok: true,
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
    fn cleans_legacy_setup_generated_while_preserving_all_user_generated() {
        let tmp = TmpRepo::new("clean-legacy");
        let g = Git::discover(&tmp.0, false).unwrap();

        g.checked(&["config", "--local", "--add", KEY_GENERATED, "custom.gen"])
            .unwrap();
        let plain = check(Some(&g), true).unwrap().unwrap();
        assert!(plain.ok && plain.legacy_managed.is_empty() && plain.unowned.is_empty());
        assert!(step_record(&g).unwrap().is_none());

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
            KEY_SETUP_GENERATED,
            ".claude/settings.json",
        ])
        .unwrap();

        let legacy = check(Some(&g), true).unwrap().unwrap();
        assert!(legacy.ok);
        assert_eq!(legacy.legacy_managed, vec![".claude/settings.json"]);
        assert_eq!(legacy.unowned, vec![".claude/settings.json"]);

        let (step, will_clear) = step_record(&g).unwrap().unwrap();
        assert!(will_clear);
        assert_eq!(step.status, StepStatus::Planned);
        assert!(clear_legacy_managed(&g).unwrap());
        assert!(g.config_local_all(KEY_SETUP_GENERATED).unwrap().is_empty());
        assert_eq!(
            g.config_local_all(KEY_GENERATED).unwrap(),
            vec!["custom.gen", ".claude/settings.json"]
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
