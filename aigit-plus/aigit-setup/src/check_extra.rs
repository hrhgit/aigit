//! `--check` 里额外宿主的部分：完整检查时并进问题清单与宿主汇总，`--check --host <id>` 只查这一家。

use crate::Result;
use crate::check::{CheckReport, HostCheck};
use crate::config::{self, SavedConfig};
use crate::ext_hosts::HostNotice;
use crate::notices::HostSummary;
use crate::repo::{self, RepoContext};
use crate::steps::StepRecord;
use crate::versions::{probe_aigit_version, probe_setup_version, summarize_versions};
use crate::{ext_hosts_steps, ext_targets};
use std::path::Path;

/// 没接好的额外宿主写进问题清单。
pub(crate) fn note_problems(extra: &[HostCheck], problems: &mut Vec<String>) {
    for h in extra.iter().filter(|h| !h.ok) {
        if let Some(p) = &h.problem {
            problems.push(format!("额外宿主 {}：{p}", h.name));
        }
    }
}

/// 未装的仅全局宿主在项目范围只提示。即使安装齐全，也可能需要重新信任。
fn summarize(
    summary: &mut HostSummary,
    id: &str,
    connected: bool,
    optional: bool,
    notices: &[HostNotice],
) {
    summary.codex_needs_trust |= id == aigit_host_kit::Bundled::Codex.as_str()
        && notices
            .iter()
            .any(|n| matches!(n.code.as_str(), "manual_trust" | "hook_trust_required"));
    if !connected {
        if optional {
            summary.needs_global.push(id.into());
        } else {
            summary.incomplete.push(id.into());
        }
        return;
    }
    summary.connected.push(id.into());
    for notice in notices {
        if !summary.notices.contains(notice) {
            summary.notices.push(notice.clone());
        }
    }
}

pub(crate) fn add_to_summary(extra: &[HostCheck], summary: &mut HostSummary) {
    for h in extra {
        summarize(
            summary,
            &h.name,
            h.ok && h.installed,
            h.ok && !h.installed,
            &h.notices,
        );
    }
}

/// 同上，用实跑或预演时额外宿主那一步拿到的结果（不再问 `aigit-agent`）。
pub(crate) fn add_steps_to_summary(steps: &[StepRecord], summary: &mut HostSummary, global: bool) {
    for h in steps.iter().flat_map(|s| &s.extra_hosts) {
        let optional = !global && ext_targets::global_only(&h.id) && h.none_installed();
        summarize(summary, &h.id, h.all_installed(), optional, &h.notices);
    }
}

/// `aigit setup --check --host <id>`：只读检查这一家额外宿主在所有工作目录上的原生 hook。
/// 中心与版本照常报出供参考，`ok` 只看这一家。
pub fn run_check_single(start: &Path, id: &str, global: bool) -> Result<CheckReport> {
    let ctx = RepoContext::inspect(start)?;
    if ctx.git.is_none() {
        return crate::err(
            "not_a_repo",
            format!("{} 不在 git 仓库里，没有额外宿主可检查", start.display()),
        );
    };
    let saved = SavedConfig::load_repo(&ctx, None)?;
    let resolved = config::resolve_at(
        &saved,
        None,
        config::FilterArgs::default(),
        Some(&ctx.start),
    )?;
    let dirs = repo::list_workdirs(&ctx);
    let mut notices = Vec::new();
    let mut hosts = ext_hosts_steps::check(&ctx, &dirs, global, Some(id), &mut notices)?;
    // Hook registration can be intact while the agent refuses every event.
    if let Some(status) = crate::plugins::query_plugin_status(&ctx, config::Plugin::Agent)
        && let Some(reason) = crate::plugins::repair_notice(&status)
    {
        for host in hosts.iter_mut().filter(|h| h.ok) {
            host.ok = false;
            host.problem = Some(reason.to_owned());
            host.hint = Some("运行 aigit setup --repair".into());
        }
    }
    let mut problems = Vec::new();
    note_problems(&hosts, &mut problems);
    let mut summary = HostSummary::default();
    add_to_summary(&hosts, &mut summary);
    let versions = summarize_versions(
        probe_aigit_version(),
        probe_setup_version(ctx.git.as_ref(), &ctx.start)?,
        Vec::new(),
    );
    Ok(CheckReport {
        ok: hosts.iter().all(|h| h.ok),
        mode: "check",
        role: resolved.role,
        configured_role: saved.role,
        only: None,
        skip: None,
        global,
        center: repo::inspect_center(&ctx),
        main_hook: None,
        plugins: Vec::new(),
        hosts,
        versions,
        problems,
        dir_hook_registered: None,
        dir_hook_problem: None,
        dir_hook_hint: None,
        generated: None,
        exclude: None,
        unclaimed: Vec::new(),
        host_summary: Some(summary),
        notices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_host_trust_notice_is_shown_once_without_marking_codex() {
        let mut summary = HostSummary::default();
        let notice = HostNotice::new("manual_trust", "请确认 demo 的配置");
        let notices = [notice.clone(), notice];
        summarize(&mut summary, "demo", false, true, &notices);
        assert!(summary.notices.is_empty());
        summarize(&mut summary, "other", true, false, &notices);
        assert_eq!(summary.notices, notices[..1]);
        assert!(!summary.codex_needs_trust);
    }
}
