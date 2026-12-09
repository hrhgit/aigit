//! `aigit setup --remove [--purge]` 的规划与执行：反序撤宿主 hook（含所有本机工作目录）、
//! 撤 `info/exclude` 标记块与 `setup` 事件登记、卸插件、清配置，默认保留中心，加 `--purge` 才删中心。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::exclude;
use crate::hosts::{self, Host, HostInspection};
use crate::on_event;
use crate::plugins;
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus};
use crate::{Error, Result, err};
use std::path::PathBuf;

/// `aigit setup --remove` 的参数。
pub struct RemoveOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub global: bool,
    pub dry_run: bool,
    pub purge: bool,
}

enum RemoveAction {
    Host {
        insp: Box<HostInspection>,
        target_dir: Option<PathBuf>,
        global: bool,
    },
    OrphanAgyProject(PathBuf),
    RemoveExclude,
    UnregisterDirHook,
    Plugin(Plugin),
    ClearConfig,
    PurgeCenter,
}

struct PlannedRemove {
    record: StepRecord,
    action: Option<RemoveAction>,
    disclose_global: bool,
}

/// 规划并执行（或仅预览 `--dry-run`）一次 `aigit setup --remove`。
pub fn run_remove(opts: &RemoveOpts, emit: &mut dyn FnMut(&str)) -> Result<RunReport> {
    let ctx = RepoContext::inspect(&opts.start)?;
    let Some(git) = ctx.git.as_ref() else {
        return err(
            "not_a_repo",
            format!("{} 不在 git 仓库里，无需卸载", opts.start.display()),
        );
    };
    let saved = SavedConfig::load(Some(git))?;
    let resolved = config::resolve(
        &saved,
        opts.role,
        opts.only.as_deref(),
        opts.skip.as_deref(),
    )?;
    let partial = opts.only.is_some() || opts.skip.is_some();
    let mode = if opts.dry_run {
        RunMode::RemoveDryRun
    } else {
        RunMode::Remove
    };
    let mut report = RunReport::new(mode, resolved.role, opts.global, resolved.plugins.clone());

    let plan = build_remove_plan(&ctx, &saved, &resolved, opts, partial)?;

    if opts.dry_run {
        for p in plan {
            if p.record.status == StepStatus::Blocked && report.ok {
                report.mark_failed(
                    p.record.id.clone(),
                    p.record.error.as_deref().unwrap_or("blocked"),
                    p.record
                        .message
                        .clone()
                        .unwrap_or_else(|| "前置条件不满足".into()),
                    p.record.hint.clone(),
                );
            }
            report.steps.push(p.record);
        }
        return Ok(report);
    }

    let mut stopped = false;
    for planned in plan {
        let mut rec = planned.record;
        if stopped {
            rec.status = StepStatus::NotRun;
            report.steps.push(rec);
            continue;
        }
        let Some(action) = planned.action else {
            report.steps.push(rec);
            continue;
        };
        if planned.disclose_global && !rec.affects.is_empty() {
            emit(&format!(
                "即将修改用户全局配置（{}）：{}",
                rec.target,
                rec.affects.join("、")
            ));
        }
        match execute_one(&ctx, action) {
            Ok(changed) => {
                rec.status = StepStatus::Done;
                rec.changed = changed;
                report.changed |= changed;
            }
            Err((e, hint)) => {
                let code = e.code;
                let msg = e.message;
                rec.status = StepStatus::Failed;
                rec.error = Some(code.into());
                rec.message = Some(msg.clone());
                rec.hint = hint.clone();
                report.mark_failed(rec.id.clone(), code, msg, hint);
                stopped = true;
            }
        }
        report.steps.push(rec);
    }
    Ok(report)
}

fn build_remove_plan(
    ctx: &RepoContext,
    saved: &SavedConfig,
    cfg: &ResolvedConfig,
    opts: &RemoveOpts,
    partial: bool,
) -> Result<Vec<PlannedRemove>> {
    let git = ctx.git.as_ref().expect("checked above");
    let mut steps = Vec::new();
    let touches_agent = cfg.plugins.contains(&Plugin::Agent)
        || (!partial && saved.managed.contains(&Plugin::Agent));

    // 1. 撤宿主 hook、info/exclude 与 setup 自身事件登记。
    if touches_agent {
        add_host_remove_steps(ctx, cfg, opts.global, &mut steps);
        if !ctx.bare {
            steps.push(make_exclude_remove_step(ctx)?);
            steps.push(make_dir_hook_remove_step(git)?);
        }
    } else if !partial {
        if exclude::inspect(git, ctx.project_dir())?.has_block {
            steps.push(make_exclude_remove_step(ctx)?);
        }
        if on_event::is_registered_any(git)? {
            steps.push(make_dir_hook_remove_step(git)?);
        }
    }

    // 2. 反序卸载插件（把 saved.managed 里的也并进来，避免漏卸切换角色留下的插件）。
    let mut targets = cfg.plugins.clone();
    if !partial {
        for &p in &saved.managed {
            if !targets.contains(&p) {
                targets.push(p);
            }
        }
    }
    targets.reverse();
    for plugin in targets {
        let installed = plugins::is_installed_any(ctx, plugin)?;
        steps.push(make_plugin_remove_step(plugin, installed));
    }

    // 3. 清除 aigit-setup.* 本地配置（未指定局部 --only/--skip 时）。
    if !partial {
        let has_saved = saved.role.is_some()
            || saved.only.is_some()
            || saved.skip.is_some()
            || !saved.managed.is_empty();
        let rec = StepRecord::simple(
            "config",
            "config",
            "aigit-setup.*",
            if has_saved {
                StepStatus::Planned
            } else {
                StepStatus::Skip
            },
            "git config --local --remove-section aigit-setup",
        )
        .with_affects(if has_saved {
            vec![".git/config (aigit-setup.*)".into()]
        } else {
            Vec::new()
        })
        .with_note((!has_saved).then(|| "没有 aigit-setup.* 配置，跳过".into()));
        steps.push(PlannedRemove {
            record: rec,
            action: has_saved.then_some(RemoveAction::ClearConfig),
            disclose_global: false,
        });
    }

    // 4. 中心：默认保留，加 --purge 才删。
    steps.push(make_purge_step(ctx, opts.purge));
    Ok(steps)
}

fn skip_remove(
    id: impl Into<String>,
    kind: &'static str,
    target: impl Into<String>,
    command: impl Into<String>,
    note: impl Into<String>,
) -> PlannedRemove {
    PlannedRemove {
        record: StepRecord::simple(id, kind, target, StepStatus::Skip, command)
            .with_note(Some(note.into())),
        action: None,
        disclose_global: false,
    }
}

fn make_exclude_remove_step(ctx: &RepoContext) -> Result<PlannedRemove> {
    let git = ctx.git.as_ref().expect("checked above");
    let insp = exclude::inspect(git, ctx.project_dir())?;
    let cmd = "从 info/exclude 撤掉 .claude/、.agents/";
    if !insp.has_block {
        return Ok(skip_remove(
            "exclude",
            "exclude_remove",
            "info/exclude",
            cmd,
            "未写入，跳过",
        ));
    }
    let rec = StepRecord::simple(
        "exclude",
        "exclude_remove",
        "info/exclude",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![insp.path.display().to_string()]);
    Ok(PlannedRemove {
        record: rec,
        action: Some(RemoveAction::RemoveExclude),
        disclose_global: false,
    })
}

fn make_dir_hook_remove_step(git: &aigit_plugin_kit::git::Git) -> Result<PlannedRemove> {
    let cmd = "aigit plugin remove setup --on-event --status";
    if !on_event::is_registered_any(git)? {
        return Ok(skip_remove(
            "setup:on-event",
            "setup_hook_uninstall",
            "setup",
            cmd,
            "未登记，跳过",
        ));
    }
    let rec = StepRecord::simple(
        "setup:on-event",
        "setup_hook_uninstall",
        "setup",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(vec![".git/config".into()]);
    Ok(PlannedRemove {
        record: rec,
        action: Some(RemoveAction::UnregisterDirHook),
        disclose_global: false,
    })
}

fn add_host_remove_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    steps: &mut Vec<PlannedRemove>,
) {
    let workdirs = repo::list_workdirs(ctx);
    let mut saw_agy = false;
    for host in Host::ALL {
        if global || !host.supports_project() || workdirs.len() <= 1 {
            let dir = workdirs.first().map(PathBuf::as_path).or(ctx.project_dir());
            if let Some(insp) = hosts::inspect_one(host, dir, &cfg.dsh_profiles) {
                if host == Host::Agy {
                    saw_agy = true;
                }
                steps.push(make_host_remove_step(
                    insp,
                    dir.map(PathBuf::from),
                    format!("host:{}", host.as_str()),
                    host.as_str().to_string(),
                    global,
                ));
            }
            if global && host.supports_project() {
                add_project_host_removes(host, &workdirs, &cfg.dsh_profiles, steps);
            }
            continue;
        }
        for (idx, dir) in workdirs.iter().enumerate() {
            let Some(insp) = hosts::inspect_one(host, Some(dir.as_path()), &cfg.dsh_profiles)
            else {
                break;
            };
            if host == Host::Agy {
                saw_agy = true;
            }
            let label = hosts::dir_label(dir, &workdirs);
            let (id, target) = if idx == 0 {
                (format!("host:{}", host.as_str()), host.as_str().to_string())
            } else {
                (
                    format!("host:{}:{label}", host.as_str()),
                    format!("{} ({label})", host.as_str()),
                )
            };
            steps.push(make_host_remove_step(
                insp,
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
                let label = hosts::dir_label(dir, &workdirs);
                let (id, target) = if idx == 0 {
                    ("host:agy".to_string(), "agy".to_string())
                } else {
                    (format!("host:agy:{label}"), format!("agy ({label})"))
                };
                steps.push(make_orphan_agy_remove_step(dir, id, target));
            }
        }
    }
}

/// `--remove --global` 时，仓库里顺手留下的项目级 hook 也一并撤掉，免得撤掉 `info/exclude` 后残留未跟踪文件。
fn add_project_host_removes(
    host: Host,
    workdirs: &[PathBuf],
    dsh_profiles: &[String],
    steps: &mut Vec<PlannedRemove>,
) {
    for dir in workdirs {
        let Some(insp) = hosts::inspect_one(host, Some(dir.as_path()), dsh_profiles) else {
            break;
        };
        if !insp.project_installed {
            continue;
        }
        let label = hosts::dir_label(dir, workdirs);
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
            insp,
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
        let note = if insp.global_installed
            || insp.global_outdated
            || !insp.dsh_installed_profiles.is_empty()
        {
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
    let should_remove = if global {
        insp.global_installed
            || insp.global_disabled
            || insp.global_outdated
            || !insp.dsh_installed_profiles.is_empty()
    } else {
        insp.project_installed
    };
    if !should_remove {
        let note = if !global && (insp.global_installed || insp.global_outdated) {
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

fn make_plugin_remove_step(plugin: Plugin, installed: bool) -> PlannedRemove {
    let name = plugin.as_str();
    let command = plugins::uninstall_command_label(plugin).to_string();
    if !installed {
        return skip_remove(
            format!("uninstall:{name}"),
            "plugin_uninstall",
            name,
            command,
            "未登记，跳过",
        );
    }
    let missing_bin = crate::platform::find_program(plugin.program_name()).is_none();
    let rec = StepRecord::simple(
        format!("uninstall:{name}"),
        "plugin_uninstall",
        name,
        if missing_bin {
            StepStatus::Blocked
        } else {
            StepStatus::Planned
        },
        command,
    )
    .with_affects(vec![".git/config".into()])
    .with_error(
        missing_bin.then(|| "plugin_not_found".into()),
        missing_bin.then(|| {
            format!(
                "PATH 上找不到程序 {}，无法运行卸载命令",
                plugin.program_name()
            )
        }),
        missing_bin
            .then(|| format!("如程序已卸载，可手动运行 aigit plugin remove {name} 清理登记")),
    );
    PlannedRemove {
        record: rec,
        action: Some(RemoveAction::Plugin(plugin)),
        disclose_global: false,
    }
}

fn make_purge_step(ctx: &RepoContext, purge: bool) -> PlannedRemove {
    let center = repo::inspect_center(ctx);
    let data_exists = ctx.git.as_ref().is_some_and(|g| g.data_dir.exists());
    if !purge {
        return skip_remove(
            "purge",
            "purge",
            "center",
            "保留中心（加 --purge 才删除 .git/aigit/）",
            "中心已保留；如需一并删除中心请运行 aigit setup --remove --purge",
        );
    }
    if !center.initialized && !data_exists {
        return skip_remove(
            "purge",
            "purge",
            "center",
            "删除中心（.git/aigit/ 与 refs/aigit/*）",
            "中心不存在，跳过",
        );
    }
    let rec = StepRecord::simple(
        "purge",
        "purge",
        "center",
        StepStatus::Planned,
        "删除中心（.git/aigit/、refs/aigit/* 与 aigit 钩子）",
    )
    .with_affects(vec![
        ".git/aigit/".into(),
        "refs/aigit/*".into(),
        ".git/hooks/".into(),
    ]);
    PlannedRemove {
        record: rec,
        action: Some(RemoveAction::PurgeCenter),
        disclose_global: false,
    }
}

fn execute_one(
    ctx: &RepoContext,
    action: RemoveAction,
) -> std::result::Result<bool, (Error, Option<String>)> {
    let git = ctx
        .git
        .as_ref()
        .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
    match action {
        RemoveAction::Host {
            insp,
            target_dir,
            global,
        } => {
            let name = insp.host.as_str();
            let dir = target_dir.as_deref().or(ctx.project_dir());
            let cwd = dir.unwrap_or_else(|| ctx.aigit_cwd());
            hosts::remove_host(&insp, dir, cwd, global).map_err(|e| {
                (
                    e,
                    Some(format!("请检查 {name} CLI 后重跑 aigit setup --remove")),
                )
            })
        }
        RemoveAction::OrphanAgyProject(root) => {
            hosts::remove_orphan_agy_project(&root).map_err(|e| (e, None))
        }
        RemoveAction::RemoveExclude => exclude::remove(git).map_err(|e| (e, None)),
        RemoveAction::UnregisterDirHook => on_event::unregister(ctx).map_err(|e| (e, None)),
        RemoveAction::Plugin(plugin) => {
            let out = plugins::uninstall_plugin(ctx, plugin).map_err(|e| {
                let hint = if e.code == "plugin_not_found" {
                    Some(format!(
                        "如程序已卸载，可手动运行 aigit plugin remove {} 清理登记",
                        plugin.as_str()
                    ))
                } else {
                    Some("修好后重跑 aigit setup --remove".into())
                };
                (e, hint)
            })?;
            Ok(out.changed)
        }
        RemoveAction::ClearConfig => config::clear(git).map_err(|e| (e, None)),
        RemoveAction::PurgeCenter => repo::purge_center(git).map_err(|e| (e, None)),
    }
}
