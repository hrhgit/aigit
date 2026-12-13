//! `--check` 里额外宿主的部分：完整检查时并进问题清单与宿主汇总，`--check --host <id>` 只查这一家。

use crate::Result;
use crate::check::{CheckReport, HostCheck};
use crate::config::{self, SavedConfig};
use crate::ext_hosts_steps;
use crate::notices::HostSummary;
use crate::repo::{self, RepoContext};
use crate::steps::StepRecord;
use crate::versions::{probe_aigit_version, probe_setup_version, summarize_versions};
use std::path::Path;

/// 没接好的额外宿主写进问题清单。
pub(crate) fn note_problems(extra: &[HostCheck], problems: &mut Vec<String>) {
    for h in extra.iter().filter(|h| !h.ok) {
        if let Some(p) = &h.problem {
            problems.push(format!("额外宿主 {}：{p}", h.name));
        }
    }
}

/// 额外宿主并进一行宿主汇总：都接好算“已接上”，否则算“未接全”。
pub(crate) fn add_to_summary(extra: &[HostCheck], summary: &mut HostSummary) {
    for h in extra {
        let list = if h.ok {
            &mut summary.connected
        } else {
            &mut summary.incomplete
        };
        list.push(h.name.clone());
    }
}

/// 同上，用实跑或预演时额外宿主那一步拿到的结果（不再问底座）。
pub(crate) fn add_steps_to_summary(steps: &[StepRecord], summary: &mut HostSummary) {
    for h in steps.iter().flat_map(|s| &s.extra_hosts) {
        let list = if h.all_installed() {
            &mut summary.connected
        } else {
            &mut summary.incomplete
        };
        list.push(h.id.clone());
    }
}

/// `aigit setup --check --host <id>`：只读检查这一家额外宿主在所有工作目录上的原生 hook。
/// 中心与版本照常报出供参考，`ok` 只看这一家。
pub fn run_check_single(start: &Path, id: &str, global: bool) -> Result<CheckReport> {
    let ctx = RepoContext::inspect(start)?;
    let Some(git) = &ctx.git else {
        return crate::err(
            "not_a_repo",
            format!("{} 不在 git 仓库里，没有额外宿主可检查", start.display()),
        );
    };
    let saved = SavedConfig::load(Some(git))?;
    let resolved = config::resolve(&saved, None, config::FilterArgs::default())?;
    let dirs = repo::list_workdirs(&ctx);
    let hosts = ext_hosts_steps::check(&ctx, &dirs, global, Some(id))?;
    let mut problems = Vec::new();
    note_problems(&hosts, &mut problems);
    let mut summary = HostSummary::default();
    add_to_summary(&hosts, &mut summary);
    let versions = summarize_versions(
        probe_aigit_version(),
        probe_setup_version(ctx.git.as_ref()),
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
        notices: Vec::new(),
    })
}
