//! `aigit setup --remove` 撤掉各宿主 hook（含所有本机工作目录与孤立 agy 目录）的步骤构造器。

use crate::config::ResolvedConfig;
use crate::hosts::{self, Host, HostInspection};
use crate::remove::{PlannedRemove, RemoveAction, skip_remove};
use crate::repo::{self, RepoContext};
use crate::steps::{StepRecord, StepStatus};
use std::path::PathBuf;

/// 返回本次的工作目录，供后面额外宿主那一步复用。
pub(crate) fn add_host_remove_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    steps: &mut Vec<PlannedRemove>,
) -> Vec<PathBuf> {
    let workdirs = repo::list_workdirs(ctx);
    let labels = hosts::dir_labels(&workdirs);
    let scan = hosts::scan_all(&workdirs, ctx.project_dir(), &cfg.dsh_profiles, true);
    let mut saw_agy = false;
    for report in &scan {
        let Some(probed) = &report.probe else {
            continue;
        };
        let host = report.host;
        if host == Host::Agy {
            saw_agy = true;
        }
        if global || !host.supports_project() || workdirs.len() <= 1 {
            let dir = workdirs.first().map(PathBuf::as_path).or(ctx.project_dir());
            steps.push(make_host_remove_step(
                probed.single.clone(),
                dir.map(PathBuf::from),
                format!("host:{}", host.as_str()),
                host.as_str().to_string(),
                global,
            ));
            if global && host.supports_project() {
                add_project_host_removes(host, &workdirs, &labels, &probed.per_dir, steps);
            }
            continue;
        }
        for ((idx, dir), insp) in workdirs.iter().enumerate().zip(probed.per_dir.iter()) {
            let label = &labels[idx];
            let (id, target) = if idx == 0 {
                (format!("host:{}", host.as_str()), host.as_str().to_string())
            } else {
                (
                    format!("host:{}:{label}", host.as_str()),
                    format!("{} ({label})", host.as_str()),
                )
            };
            steps.push(make_host_remove_step(
                insp.clone(),
                Some(dir.clone()),
                id,
                target,
                false,
            ));
        }
    }
    if !saw_agy {
        for (idx, dir) in workdirs.iter().enumerate() {
            if hosts::has_orphan_agy_project(Some(dir.as_path())) {
                let label = &labels[idx];
                let (id, target) = if idx == 0 {
                    ("host:agy".to_string(), "agy".to_string())
                } else {
                    (format!("host:agy:{label}"), format!("agy ({label})"))
                };
                steps.push(make_orphan_agy_remove_step(dir, id, target));
            }
        }
    }
    workdirs
}

/// `--remove --global` 时，仓库里顺手留下的项目级 hook 也一并撤掉，免得撤掉 `info/exclude` 后残留未跟踪文件。
fn add_project_host_removes(
    host: Host,
    workdirs: &[PathBuf],
    labels: &[String],
    per_dir: &[HostInspection],
    steps: &mut Vec<PlannedRemove>,
) {
    for ((idx, dir), insp) in workdirs.iter().enumerate().zip(per_dir.iter()) {
        if !insp.project_installed {
            continue;
        }
        let label = &labels[idx];
        let (id, target) = if workdirs.len() <= 1 {
            (
                format!("host:{}:project", host.as_str()),
                format!("{} (project)", host.as_str()),
            )
        } else {
            (
                format!("host:{}:project:{label}", host.as_str()),
                format!("{} (project, {label})", host.as_str()),
            )
        };
        steps.push(make_host_remove_step(
            insp.clone(),
            Some(dir.clone()),
            id,
            target,
            false,
        ));
    }
}

fn make_host_remove_step(
    insp: HostInspection,
    target_dir: Option<PathBuf>,
    step_id: String,
    target_label: String,
    global: bool,
) -> PlannedRemove {
    let affects = insp.affects(global);
    if !global && !insp.host.supports_project() {
        let note = if insp.global_installed || !insp.dsh_installed_profiles.is_empty() {
            "装在用户全局，默认不改动；如需一并撤掉请加 --global"
        } else {
            "未安装，跳过"
        };
        return skip_remove(
            step_id,
            "host_uninstall",
            target_label,
            insp.remove_command_label(true),
            note,
        );
    }
    if let Some(p) = insp.protected(global).filter(|p| p.block_removal) {
        return skip_remove(
            step_id,
            "host_uninstall",
            target_label,
            insp.remove_command_label(global),
            p.problem,
        );
    }
    let should_remove = if global {
        insp.global_installed || insp.global_disabled || !insp.dsh_installed_profiles.is_empty()
    } else {
        insp.project_installed
    };
    if !should_remove {
        let note = if !global && insp.global_installed {
            "本仓库未装项目级 hook（用户全局仍装着；如需撤掉全局请加 --global）"
        } else {
            "未安装，跳过"
        };
        return skip_remove(
            step_id,
            "host_uninstall",
            target_label,
            insp.remove_command_label(global),
            note,
        );
    }
    let rec = StepRecord::simple(
        step_id,
        "host_uninstall",
        target_label,
        StepStatus::Planned,
        insp.remove_command_label(global),
    )
    .with_affects(affects);
    PlannedRemove {
        record: rec,
        action: Some(RemoveAction::Host {
            insp: Box::new(insp),
            target_dir,
            global,
        }),
        disclose_global: global,
    }
}

fn make_orphan_agy_remove_step(
    dir: &std::path::Path,
    step_id: String,
    target_label: String,
) -> PlannedRemove {
    let target_dir = hosts::agy::project_dir(dir).display().to_string();
    let rec = StepRecord::simple(
        step_id,
        "host_uninstall",
        target_label,
        StepStatus::Planned,
        "删除 .agents/plugins/aigit-agent/",
    )
    .with_affects(vec![target_dir]);
    PlannedRemove {
        record: rec,
        action: Some(RemoveAction::OrphanAgyProject(dir.to_path_buf())),
        disclose_global: false,
    }
}
