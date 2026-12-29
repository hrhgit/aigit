//! `aigit plugins` 给人看的中文终端输出格式化。

use super::repos::RepoSyncReport;
use super::store::{ApplyReport, CheckReport, RemoveReport, RollbackReport};

pub(crate) fn render_apply(apply: &ApplyReport, repos: &RepoSyncReport) -> String {
    let prefix = if apply.dry_run { "[预演] " } else { "" };
    let mut lines = Vec::new();
    if apply.applied.is_empty() {
        lines.push(format!("{prefix}已是最新，无需安装或升级"));
    } else {
        for u in &apply.applied {
            let action = match &u.from {
                None => format!("安装 {}", u.to),
                Some(old) if old == &u.to => format!("重装 {}", u.to),
                Some(old) => format!("{old} -> {}", u.to),
            };
            lines.push(format!("{prefix}{}：{action}", u.id));
        }
    }
    for s in &apply.skills {
        if let Some(reason) = &s.reason {
            lines.push(format!(
                "{prefix}技能 {}（{}）：{reason}",
                s.name,
                s.target.display()
            ));
        } else if matches!(
            s.status.as_str(),
            "installed" | "updated" | "would_install" | "would_update"
        ) {
            lines.push(format!(
                "{prefix}技能 {}：{}（{}）",
                s.name,
                s.status,
                s.target.display()
            ));
        }
    }
    for r in &repos.synced {
        let detail = r
            .plugins
            .iter()
            .map(|p| {
                let mut tags = Vec::new();
                if p.registration_updated || p.aligned {
                    tags.push("已对齐");
                }
                if p.restarted {
                    tags.push("已热重启");
                }
                if let Some(w) = &p.warning {
                    return format!("{}（警告：{w}）", p.id);
                }
                if tags.is_empty() {
                    p.id.clone()
                } else {
                    format!("{}({})", p.id, tags.join("/"))
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("{prefix}仓库 {}：{detail}", r.repo));
    }
    for gone in &repos.pruned {
        lines.push(format!("{prefix}已清理失效仓库记录：{gone}"));
    }
    lines.join("\n")
}

pub(crate) fn render_remove(report: &RemoveReport) -> String {
    let prefix = if report.dry_run { "[预演] " } else { "" };
    if report.removed.is_empty() {
        format!("{prefix}没有需要卸载的插件")
    } else {
        format!("{prefix}已卸载：{}", report.removed.join("、"))
    }
}

pub(crate) fn render_rollback(report: &RollbackReport, repos: &RepoSyncReport) -> String {
    let prefix = if report.dry_run { "[预演] " } else { "" };
    let mut lines: Vec<String> = report
        .items
        .iter()
        .map(|it| match (&it.from, &it.to) {
            (Some(f), Some(t)) => format!("{prefix}{}：{f} -> {t}", it.id),
            (Some(f), None) => format!("{prefix}{}：停用 {f}", it.id),
            (None, Some(t)) => format!("{prefix}{}：恢复 {t}", it.id),
            (None, None) => format!("{prefix}{}：无变化", it.id),
        })
        .collect();
    for r in &repos.synced {
        let restarted: Vec<&str> = r
            .plugins
            .iter()
            .filter(|p| p.restarted)
            .map(|p| p.id.as_str())
            .collect();
        if !restarted.is_empty() {
            lines.push(format!(
                "{prefix}仓库 {} 已重启：{}",
                r.repo,
                restarted.join("、")
            ));
        }
    }
    lines.join("\n")
}

pub(crate) fn render_check(report: &CheckReport) -> String {
    if report.ok {
        format!(
            "插件底座正常（{}，共 {} 个单元）",
            report.root.display(),
            report.units.len()
        )
    } else {
        let mut lines = vec![format!("发现 {} 处问题：", report.problems.len())];
        for p in &report.problems {
            lines.push(format!("  - [{}] {}：{}", p.code, p.id, p.message));
        }
        lines.join("\n")
    }
}
