//! `aigit setup --remove [--purge]` 的规划与执行：反序撤宿主 hook、卸插件、清配置，
//! 默认保留中心，加 `--purge` 才删中心。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::hosts::{self, HostInspection};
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
    Host(Box<HostInspection>),
    OrphanAgyProject,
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
    let mut report = RunReport {
        ok: true,
        mode,
        role: resolved.role,
        global: opts.global,
        changed: false,
        plugins: resolved.plugins.clone(),
        steps: Vec::new(),
        failed_step: None,
        error: None,
        message: None,
        hint: None,
        data: None,
        notices: Vec::new(),
    };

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
        match execute_one(&ctx, opts, action) {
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

    // 1. 撤宿主 hook（含 agent 时）。
    if cfg.plugins.contains(&Plugin::Agent) {
        add_host_remove_steps(ctx, cfg, opts.global, &mut steps);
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
        let installed = plugins::is_installed_any(git, plugin)?;
        steps.push(make_plugin_remove_step(plugin, installed));
    }

    // 3. 清除 aigit-setup.* 本地配置（未指定局部 --only/--skip 时）。
    if !partial {
        let has_saved = saved.role.is_some()
            || saved.only.is_some()
            || saved.skip.is_some()
            || !saved.managed.is_empty();
        steps.push(PlannedRemove {
            record: StepRecord {
                id: "config".into(),
                kind: "config".into(),
                target: "aigit-setup.*".into(),
                status: if has_saved {
                    StepStatus::Planned
                } else {
                    StepStatus::Skip
                },
                changed: false,
                command: "git config --local --remove-section aigit-setup".into(),
                affects: if has_saved {
                    vec![".git/config (aigit-setup.*)".into()]
                } else {
                    Vec::new()
                },
                note: (!has_saved).then(|| "没有 aigit-setup.* 配置，跳过".into()),
                error: None,
                message: None,
                hint: None,
            },
            action: has_saved.then_some(RemoveAction::ClearConfig),
            disclose_global: false,
        });
    }

    // 4. 中心：默认保留，加 --purge 才删。
    steps.push(make_purge_step(ctx, opts.purge));
    Ok(steps)
}

fn add_host_remove_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    steps: &mut Vec<PlannedRemove>,
) {
    let detected = hosts::detect_all(ctx.project_dir(), &cfg.dsh_profiles);
    let mut saw_agy = false;
    for insp in detected {
        if insp.host == hosts::Host::Agy {
            saw_agy = true;
        }
        steps.push(make_host_remove_step(insp, global));
    }
    if !global && !saw_agy && hosts::has_orphan_agy_project(ctx.project_dir()) {
        steps.push(make_orphan_agy_remove_step(ctx));
    }
}

fn make_host_remove_step(insp: HostInspection, global: bool) -> PlannedRemove {
    let name = insp.host.as_str();
    let affects = insp.affects(global);
    if !global && !insp.host.supports_project() {
        let note = if insp.global_installed {
            "装在用户全局，默认不改动；如需一并撤掉请加 --global"
        } else {
            "未安装，跳过"
        };
        let rec = StepRecord::simple(
            format!("host:{name}"),
            "host_uninstall",
            name,
            StepStatus::Skip,
            insp.remove_command_label(true),
        )
        .with_note(Some(note.into()));
        return PlannedRemove {
            record: rec,
            action: None,
            disclose_global: false,
        };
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
        let rec = StepRecord::simple(
            format!("host:{name}"),
            "host_uninstall",
            name,
            StepStatus::Skip,
            insp.remove_command_label(global),
        )
        .with_note(Some(note.into()));
        return PlannedRemove {
            record: rec,
            action: None,
            disclose_global: false,
        };
    }
    let rec = StepRecord::simple(
        format!("host:{name}"),
        "host_uninstall",
        name,
        StepStatus::Planned,
        insp.remove_command_label(global),
    )
    .with_affects(affects);
    PlannedRemove {
        record: rec,
        action: Some(RemoveAction::Host(Box::new(insp))),
        disclose_global: global,
    }
}

fn make_orphan_agy_remove_step(ctx: &RepoContext) -> PlannedRemove {
    let target_dir = ctx
        .project_dir()
        .map(hosts::agy::project_dir)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".agents/plugins/aigit-agent/".into());
    let rec = StepRecord::simple(
        "host:agy",
        "host_uninstall",
        "agy",
        StepStatus::Planned,
        "删除 .agents/plugins/aigit-agent/",
    )
    .with_affects(vec![target_dir]);
    PlannedRemove {
        record: rec,
        action: Some(RemoveAction::OrphanAgyProject),
        disclose_global: false,
    }
}

fn make_plugin_remove_step(plugin: Plugin, installed: bool) -> PlannedRemove {
    let name = plugin.as_str();
    let command = plugins::uninstall_command_label(plugin).to_string();
    if !installed {
        return PlannedRemove {
            record: StepRecord {
                id: format!("uninstall:{name}"),
                kind: "plugin_uninstall".into(),
                target: name.into(),
                status: StepStatus::Skip,
                changed: false,
                command,
                affects: Vec::new(),
                note: Some("未登记，跳过".into()),
                error: None,
                message: None,
                hint: None,
            },
            action: None,
            disclose_global: false,
        };
    }
    let missing_bin =
        plugin != Plugin::Web && crate::platform::find_program(plugin.program_name()).is_none();
    PlannedRemove {
        record: StepRecord {
            id: format!("uninstall:{name}"),
            kind: "plugin_uninstall".into(),
            target: name.into(),
            status: if missing_bin {
                StepStatus::Blocked
            } else {
                StepStatus::Planned
            },
            changed: false,
            command,
            affects: vec![".git/config".into()],
            note: None,
            error: missing_bin.then(|| "plugin_not_found".into()),
            message: missing_bin.then(|| {
                format!(
                    "PATH 上找不到程序 {}，无法运行卸载命令",
                    plugin.program_name()
                )
            }),
            hint: missing_bin
                .then(|| format!("如程序已卸载，可手动运行 aigit plugin remove {name} 清理登记")),
        },
        action: Some(RemoveAction::Plugin(plugin)),
        disclose_global: false,
    }
}

fn make_purge_step(ctx: &RepoContext, purge: bool) -> PlannedRemove {
    let center = repo::inspect_center(ctx);
    let data_exists = ctx.git.as_ref().is_some_and(|g| g.data_dir.exists());
    if !purge {
        return PlannedRemove {
            record: StepRecord {
                id: "purge".into(),
                kind: "purge".into(),
                target: "center".into(),
                status: StepStatus::Skip,
                changed: false,
                command: "保留中心（加 --purge 才删除 .git/aigit/）".into(),
                affects: Vec::new(),
                note: Some(
                    "中心已保留；如需一并删除中心请运行 aigit setup --remove --purge".into(),
                ),
                error: None,
                message: None,
                hint: None,
            },
            action: None,
            disclose_global: false,
        };
    }
    if !center.initialized && !data_exists {
        return PlannedRemove {
            record: StepRecord {
                id: "purge".into(),
                kind: "purge".into(),
                target: "center".into(),
                status: StepStatus::Skip,
                changed: false,
                command: "删除中心（.git/aigit/ 与 refs/aigit/*）".into(),
                affects: Vec::new(),
                note: Some("中心不存在，跳过".into()),
                error: None,
                message: None,
                hint: None,
            },
            action: None,
            disclose_global: false,
        };
    }
    PlannedRemove {
        record: StepRecord {
            id: "purge".into(),
            kind: "purge".into(),
            target: "center".into(),
            status: StepStatus::Planned,
            changed: false,
            command: "删除中心（.git/aigit/、refs/aigit/* 与 aigit 钩子）".into(),
            affects: vec![
                ".git/aigit/".into(),
                "refs/aigit/*".into(),
                ".git/hooks/".into(),
            ],
            note: None,
            error: None,
            message: None,
            hint: None,
        },
        action: Some(RemoveAction::PurgeCenter),
        disclose_global: false,
    }
}

fn execute_one(
    ctx: &RepoContext,
    opts: &RemoveOpts,
    action: RemoveAction,
) -> std::result::Result<bool, (Error, Option<String>)> {
    let git = ctx
        .git
        .as_ref()
        .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
    match action {
        RemoveAction::Host(insp) => {
            let name = insp.host.as_str();
            hosts::remove_host(&insp, ctx.project_dir(), ctx.aigit_cwd(), opts.global).map_err(
                |e| {
                    (
                        e,
                        Some(format!("请检查 {name} CLI 后重跑 aigit setup --remove")),
                    )
                },
            )
        }
        RemoveAction::OrphanAgyProject => {
            let root = ctx
                .project_dir()
                .ok_or_else(|| (Error::new("bare_repo", "裸仓库没有工作目录"), None))?;
            hosts::remove_orphan_agy_project(root).map_err(|e| (e, None))
        }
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
