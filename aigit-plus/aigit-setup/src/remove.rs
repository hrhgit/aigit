//! `aigit setup --remove [--purge]` 的规划与执行：反序撤宿主 hook（含所有本机工作目录）、
//! 撤 `info/exclude` 标记块与 `setup` 事件登记、卸插件、清配置，默认保留中心，加 `--purge` 才删中心。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::exclude;
use crate::ext_hosts;
use crate::ext_hosts_steps;
use crate::generated;
use crate::hosts::{self, HostInspection};
use crate::multi;
use crate::on_event;
use crate::owned;
use crate::owned_step;
use crate::plugins;
use crate::remove_hosts::add_host_remove_steps;
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus};
use crate::{Error, Result, err};
use std::path::{Path, PathBuf};

/// `aigit setup --remove` 的参数。
pub struct RemoveOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub no_only: bool,
    pub no_skip: bool,
    pub global: bool,
    pub dry_run: bool,
    pub purge: bool,
    /// `--host <id>`：只撤这一家额外宿主的原生 hook，别的都不动。
    pub host: Option<String>,
}

pub(crate) enum RemoveAction {
    Host {
        insp: Box<HostInspection>,
        target_dir: Option<PathBuf>,
        global: bool,
    },
    OrphanAgyProject(PathBuf),
    RefreshOwned(Vec<PathBuf>),
    RemoveExclude,
    UnregisterDirHook,
    Plugin(Plugin),
    ClearConfig,
    PurgeCenter,
    /// 一次批量调用底座撤额外宿主。
    ExtraHosts(ext_hosts::Call),
}

pub(crate) struct PlannedRemove {
    pub(crate) record: StepRecord,
    pub(crate) action: Option<RemoveAction>,
    pub(crate) disclose_global: bool,
}

/// 规划并执行（或仅预览 `--dry-run`）一次 `aigit setup --remove`。
pub fn run_remove(opts: &RemoveOpts, emit: &mut dyn FnMut(&str)) -> Result<RunReport> {
    if let Some(id) = &opts.host {
        return ext_hosts_steps::run_single(&opts.start, id, opts.global, true, opts.dry_run, emit);
    }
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
        config::FilterArgs {
            only: opts.only.as_deref(),
            skip: opts.skip.as_deref(),
            no_only: opts.no_only,
            no_skip: opts.no_skip,
        },
    )?;
    let partial = opts.only.is_some() || opts.skip.is_some();
    let mode = if opts.dry_run {
        RunMode::RemoveDryRun
    } else {
        RunMode::Remove
    };
    let mut report = RunReport::new(mode, resolved.role, opts.global, resolved.plugins.clone());
    report.only = resolved.only.clone();
    report.skip = resolved.skip.clone();

    let plan = build_remove_plan(&ctx, &saved, &resolved, opts, partial)?;

    if !partial && multi::is_multi_configured(git)? {
        report
            .notices
            .push("本仓库仍接有多机同步；如需退出多机请另行运行 aigit multi uninstall".into());
    }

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
        match execute(&ctx, action, &mut rec) {
            Ok(changed) => {
                rec.status = StepStatus::Done;
                rec.changed = changed;
                report.changed |= changed;
            }
            Err((e, hint)) => {
                let code = e.code;
                let msg = e.message;
                report.changed |= rec.changed; // 额外宿主一家失败时，别家可能已经撤了
                rec.status = StepStatus::Failed;
                rec.error = Some(code.as_ref().into());
                rec.message = Some(msg.clone());
                rec.hint = hint.clone();
                report.mark_failed(rec.id.clone(), &code, msg, hint);
                stopped = true;
            }
        }
        report.steps.push(rec);
    }
    Ok(report)
}

/// A role/filter change must remove the same project hooks as an explicit
/// uninstall, while the agent and its registration are still available.
pub(crate) fn agent_removal(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    dry_run: bool,
) -> Result<Vec<PlannedRemove>> {
    let git = ctx.git.as_ref().expect("checked above");
    let mut steps = Vec::new();
    let dirs = add_host_remove_steps(ctx, cfg, global, &mut steps);
    // 跳过来源不明的宿主时，不会经过宿主自己的卸载收尾。
    // 先撤销失效的归属记录，保留原配置。
    if let Some(record) = owned_step::plan_record(&dirs, false)
        && record.status == StepStatus::Planned
    {
        steps.insert(
            0,
            PlannedRemove {
                record,
                action: Some(RemoveAction::RefreshOwned(dirs.clone())),
                disclose_global: false,
            },
        );
    }
    if global && !dirs.is_empty() {
        let registry = aigit_host_kit::Registry::read(git.command())?;
        for host in aigit_host_kit::Bundled::ALL {
            if host.adapter().is_some()
                && host.supports_project()
                && registry.ids().iter().any(|id| id == host.as_str())
                && let Some(mut ext) = ext_hosts_steps::plan_step(
                    ctx,
                    &dirs,
                    false,
                    true,
                    dry_run,
                    Some(host.as_str()),
                )?
            {
                ext.record.id = format!("extra-hosts:project:{}", host.as_str());
                steps.push(PlannedRemove {
                    record: ext.record,
                    action: ext.call.map(RemoveAction::ExtraHosts),
                    disclose_global: false,
                });
            }
        }
    }
    if let Some(ext) = ext_hosts_steps::plan_step(ctx, &dirs, global, true, dry_run, None)? {
        steps.push(PlannedRemove {
            record: ext.record,
            action: ext.call.map(RemoveAction::ExtraHosts),
            disclose_global: global,
        });
    }
    if !ctx.bare {
        if let Some(step) = make_generated_report_step(git)? {
            steps.push(step);
        }
        steps.push(make_exclude_remove_step(ctx)?);
        steps.push(make_dir_hook_remove_step(git)?);
    }
    Ok(steps)
}

fn build_remove_plan(
    ctx: &RepoContext,
    saved: &SavedConfig,
    cfg: &ResolvedConfig,
    opts: &RemoveOpts,
    partial: bool,
) -> Result<Vec<PlannedRemove>> {
    let git = ctx.git.as_ref().expect("checked above");
    let center = repo::center_for_update(ctx)?;
    let mut steps = Vec::new();
    let touches_agent = cfg.plugins.contains(&Plugin::Agent)
        || (!partial && saved.managed.contains(&Plugin::Agent));

    // 1. 撤宿主 hook、info/exclude 与 setup 自身事件登记，并只读报告保留的旧版 aigit-setup.generated。
    if touches_agent {
        steps.extend(agent_removal(ctx, cfg, opts.global, opts.dry_run)?);
    } else if !partial {
        if !ctx.bare
            && let Some(step) = make_generated_report_step(git)?
        {
            steps.push(step);
        }
        if exclude::plan(git, ctx.project_dir(), &[])?.has_block {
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
        steps.push(make_plugin_remove_step(ctx, plugin, installed)?);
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
    steps.push(make_purge_step(ctx, center.initialized, opts.purge));
    Ok(steps)
}

pub(crate) fn skip_remove(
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

fn make_generated_report_step(git: &aigit_plugin_kit::git::Git) -> Result<Option<PlannedRemove>> {
    let Some(record) = generated::report_step_record(git)? else {
        return Ok(None);
    };
    Ok(Some(PlannedRemove {
        record,
        action: None,
        disclose_global: false,
    }))
}

fn make_exclude_remove_step(ctx: &RepoContext) -> Result<PlannedRemove> {
    let git = ctx.git.as_ref().expect("checked above");
    let plan = exclude::plan(git, ctx.project_dir(), &[])?;
    let cmd = "从 info/exclude 撤掉本程序的宿主路径";
    if !plan.has_block {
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
    .with_affects(vec![plan.path.display().to_string()])
    .with_note(
        plan.note()
            .map(|n| format!("{n}（实跑时按撤完宿主后的文件重新盘点）")),
    );
    Ok(PlannedRemove {
        record: rec,
        action: Some(RemoveAction::RemoveExclude),
        disclose_global: false,
    })
}

fn make_dir_hook_remove_step(git: &aigit_plugin_kit::git::Git) -> Result<PlannedRemove> {
    let cmd = on_event::register_command(false);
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

fn make_plugin_remove_step(
    ctx: &RepoContext,
    plugin: Plugin,
    installed: bool,
) -> Result<PlannedRemove> {
    let name = plugin.as_str();
    let command = plugins::uninstall_command_label(plugin).to_string();
    if !installed {
        return Ok(skip_remove(
            format!("uninstall:{name}"),
            "plugin_uninstall",
            name,
            command,
            "未登记，跳过",
        ));
    }
    let res = crate::program::resolve(ctx.git.as_ref(), name)?;
    let blocked_custom = res.is_blocked_custom();
    let missing_bin = !res.can_run();
    let (err_code, err_msg, err_hint) = if blocked_custom {
        let (msg, hint) = res.problem_and_hint().unwrap_or_else(|| {
            (
                format!("自定义配置 aigit.{name}.program 指向的程序已不存在"),
                format!("可手动运行 aigit plugin remove {name} 清理登记"),
            )
        });
        (Some("config".into()), Some(msg), Some(hint))
    } else if missing_bin {
        (
            Some("plugin_not_found".into()),
            Some(format!(
                "PATH 上找不到程序 {}，无法运行卸载命令",
                plugin.program_name()
            )),
            Some(format!(
                "如程序已卸载，可手动运行 aigit plugin remove {name} 清理登记"
            )),
        )
    } else {
        (None, None, None)
    };
    let rec = StepRecord::simple(
        format!("uninstall:{name}"),
        "plugin_uninstall",
        name,
        if missing_bin || blocked_custom {
            StepStatus::Blocked
        } else {
            StepStatus::Planned
        },
        command,
    )
    .with_affects(vec![".git/config".into()])
    .with_error(err_code, err_msg, err_hint);
    Ok(PlannedRemove {
        record: rec,
        action: Some(RemoveAction::Plugin(plugin)),
        disclose_global: false,
    })
}

fn make_purge_step(ctx: &RepoContext, initialized: bool, purge: bool) -> PlannedRemove {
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
    if !initialized && !data_exists {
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

/// 撤项目级宿主时动到的工作目录（撤完后据此报出留下的文件）。
fn removed_project_dir(ctx: &RepoContext, action: &RemoveAction) -> Option<PathBuf> {
    match action {
        RemoveAction::Host {
            insp, target_dir, ..
        } if insp.host.supports_project() => target_dir
            .clone()
            .or_else(|| ctx.project_dir().map(PathBuf::from)),
        RemoveAction::OrphanAgyProject(root) => Some(root.clone()),
        _ => None,
    }
}

/// 撤完宿主后这个目录里还留着、没有本程序创建依据的宿主文件（只列路径和原因）。
fn leftover_note(dir: &Path) -> Option<String> {
    let claims = owned::compute(dir);
    owned_step::unclaimed_note(&[dir.to_path_buf()], &[claims])
}

pub(crate) fn execute(
    ctx: &RepoContext,
    action: RemoveAction,
    rec: &mut StepRecord,
) -> std::result::Result<bool, (Error, Option<String>)> {
    let project_dir = removed_project_dir(ctx, &action);
    let changed = execute_one(ctx, action, rec)?;
    if let Some(note) = project_dir.and_then(|d| leftover_note(&d)) {
        rec.note = Some(note);
    }
    Ok(changed)
}

fn execute_one(
    ctx: &RepoContext,
    action: RemoveAction,
    rec: &mut StepRecord,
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
        RemoveAction::RefreshOwned(dirs) => owned_step::run(&dirs)
            .map(|(changed, note)| {
                rec.note = note;
                changed
            })
            .map_err(|e| (e, None)),
        RemoveAction::RemoveExclude => exclude::apply(git, ctx.project_dir(), &[])
            .map(|(changed, _)| changed)
            .map_err(|e| (e, None)),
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
        RemoveAction::ExtraHosts(call) => {
            ext_hosts_steps::execute(&call, ctx, rec).map(|(changed, _)| changed)
        }
    }
}
