//! `aigit setup` 与 `--dry-run` 的编排与顺序执行（遇错即停、不回滚、可重跑补齐）。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::exclude;
use crate::generated;
use crate::hosts::{self, Host, HostInspection, HostReport};
use crate::notices;
use crate::on_event;
use crate::parallel::map_parallel;
use crate::plan_steps::{
    add_host_install_steps, append_stale_steps, make_config_step, make_dir_hook_step,
    make_exclude_step, make_generated_step, make_init_step, make_plugin_install_step,
};
use crate::plugins;
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus, hint_for_error};
use crate::{Error, Result};
use serde_json::Value;
use std::path::PathBuf;

/// `aigit setup` 的参数。
pub struct SetupOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub global: bool,
    pub dry_run: bool,
    pub main_branch: Option<String>,
}

pub(crate) enum Action {
    Init {
        main_branch: Option<String>,
    },
    SaveConfig,
    UninstallPlugin(Plugin),
    UnregisterDirHook,
    RemoveExclude,
    RemoveGenerated,
    InstallPlugin(Plugin),
    RegisterDirHook,
    ApplyExclude,
    ApplyGenerated(Vec<String>),
    InstallHost {
        insp: Box<HostInspection>,
        target_dir: Option<PathBuf>,
    },
}

pub(crate) struct PlannedStep {
    pub(crate) record: StepRecord,
    pub(crate) action: Option<Action>,
    pub(crate) disclose_global: bool,
}

struct SetupPlan {
    steps: Vec<PlannedStep>,
    workdirs: Vec<PathBuf>,
    host_scan: Vec<HostReport>,
    test_status: Option<Value>,
}

#[derive(Default)]
struct ExecutionEffects {
    touched_hosts: Vec<(Host, Option<PathBuf>)>,
    recheck_test: bool,
}

/// 规划并执行（或仅预览 `--dry-run`）一次 `aigit setup`。
pub fn run_setup(opts: &SetupOpts, emit: &mut dyn FnMut(&str)) -> Result<RunReport> {
    let mut ctx = RepoContext::inspect(&opts.start)?;
    let saved = SavedConfig::load(ctx.git.as_ref())?;
    let resolved = config::resolve(
        &saved,
        opts.role,
        opts.only.as_deref(),
        opts.skip.as_deref(),
    )?;
    let mode = if opts.dry_run {
        RunMode::DryRun
    } else {
        RunMode::Setup
    };
    let mut report = RunReport::new(mode, resolved.role, opts.global, resolved.plugins.clone());
    let mut built = build_setup_plan(&ctx, &resolved, opts)?;

    if opts.dry_run {
        finish_dry_run(&mut report, built.steps);
        attach_post_notices(
            &ctx,
            &resolved,
            opts.global,
            false,
            &built.workdirs,
            &mut built.host_scan,
            built.test_status.as_ref(),
            &ExecutionEffects::default(),
            &mut report,
        );
        return Ok(report);
    }
    let effects = execute_setup_plan(&mut ctx, &resolved, opts, built.steps, &mut report, emit);
    attach_post_notices(
        &ctx,
        &resolved,
        opts.global,
        true,
        &built.workdirs,
        &mut built.host_scan,
        built.test_status.as_ref(),
        &effects,
        &mut report,
    );
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn attach_post_notices(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    global: bool,
    query_test: bool,
    workdirs: &[PathBuf],
    host_scan: &mut [HostReport],
    cached_test_status: Option<&Value>,
    effects: &ExecutionEffects,
    report: &mut RunReport,
) {
    if cfg.plugins.contains(&Plugin::Agent) {
        if !effects.touched_hosts.is_empty() {
            hosts::refresh_touched(
                host_scan,
                workdirs,
                ctx.project_dir(),
                &cfg.dsh_profiles,
                global,
                &effects.touched_hosts,
            );
        }
        report.host_summary = Some(notices::summarize_hosts_from_scan(
            host_scan, workdirs, global,
        ));
    }
    if query_test && report.ok && cfg.plugins.contains(&Plugin::Test) {
        let fresh;
        let test_st = if !effects.recheck_test && cached_test_status.is_some() {
            cached_test_status
        } else {
            fresh = plugins::query_plugin_status(ctx, Plugin::Test);
            fresh.as_ref()
        };
        if let Some(notice) = notices::unconfigured_test_notice(test_st, ctx.project_dir()) {
            report.notices.push(notice);
        }
    }
}

fn build_setup_plan(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
) -> Result<SetupPlan> {
    let mut steps = Vec::new();
    let center = repo::inspect_center(ctx);
    steps.push(make_init_step(&center, opts.main_branch.as_deref()));
    steps.push(make_config_step(cfg));

    append_stale_steps(ctx, cfg, &mut steps)?;

    let inspected: Vec<Result<plugins::PluginInspection>> =
        map_parallel(&cfg.plugins, |&plugin| plugins::inspect_plugin(ctx, plugin));
    let mut test_status: Option<Value> = None;
    for item in inspected {
        let insp = item?;
        if insp.plugin == Plugin::Test {
            test_status = insp.status.clone();
        }
        steps.push(make_plugin_install_step(&insp));
    }

    let mut workdirs = Vec::new();
    let mut host_scan = Vec::new();
    if cfg.plugins.contains(&Plugin::Agent) {
        if !ctx.bare {
            steps.push(make_dir_hook_step(ctx)?);
            if !opts.global {
                steps.push(make_exclude_step(ctx)?);
            }
        }
        workdirs = repo::list_workdirs(ctx);
        host_scan = hosts::scan_all(
            &workdirs,
            ctx.project_dir(),
            &cfg.dsh_profiles,
            !opts.global,
        );
        add_host_install_steps(ctx, &workdirs, &host_scan, opts.global, &mut steps);
        if !ctx.bare
            && !opts.global
            && let Some(step) = make_generated_step(ctx, cfg, &host_scan)?
        {
            steps.push(step);
        }
    }
    Ok(SetupPlan {
        steps,
        workdirs,
        host_scan,
        test_status,
    })
}

fn finish_dry_run(report: &mut RunReport, plan: Vec<PlannedStep>) {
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
}

fn execute_setup_plan(
    ctx: &mut RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    plan: Vec<PlannedStep>,
    report: &mut RunReport,
    emit: &mut dyn FnMut(&str),
) -> ExecutionEffects {
    let mut stopped = false;
    let mut effects = ExecutionEffects::default();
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
        match &action {
            Action::Init { .. } | Action::InstallPlugin(Plugin::Test) => {
                effects.recheck_test = true;
            }
            Action::InstallHost { insp, target_dir } => {
                effects.touched_hosts.push((
                    insp.host,
                    target_dir
                        .clone()
                        .or_else(|| ctx.project_dir().map(PathBuf::from)),
                ));
            }
            _ => {}
        }
        match run_one_action(ctx, cfg, opts, action) {
            Ok((changed, note)) => {
                rec.status = StepStatus::Done;
                rec.changed = changed;
                if note.is_some() {
                    rec.note = note;
                }
                report.changed |= changed;
            }
            Err((e, hint)) => {
                let code = e.code;
                let msg = e.message;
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
    effects
}

fn run_one_action(
    ctx: &mut RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    action: Action,
) -> std::result::Result<(bool, Option<String>), (Error, Option<String>)> {
    match action {
        Action::Init { main_branch } => {
            repo::run_init(&opts.start, main_branch.as_deref())
                .map_err(|e| (e.clone(), hint_for_error(&e.code, None, cfg.role)))?;
            *ctx = RepoContext::inspect(&opts.start).map_err(|e| (e, None))?;
            Ok((true, None))
        }
        Action::SaveConfig => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = config::save(git, cfg).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::UninstallPlugin(plugin) => {
            let out = plugins::uninstall_plugin(ctx, plugin)
                .map_err(|e| (e.clone(), hint_for_error(&e.code, Some(plugin), cfg.role)))?;
            Ok((out.changed, out.note))
        }
        Action::UnregisterDirHook => {
            let changed = on_event::unregister(ctx).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::RemoveExclude => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = exclude::remove(git).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::RemoveGenerated => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = generated::remove(git).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::InstallPlugin(plugin) => {
            let insp = plugins::inspect_plugin(ctx, plugin).map_err(|e| (e, None))?;
            let out = plugins::install_plugin(ctx, plugin, &insp).map_err(|e| {
                let hint =
                    hint_for_error(&e.code, Some(plugin), cfg.role).or_else(|| insp.hint.clone());
                (e, hint)
            })?;
            Ok((out.changed, out.note))
        }
        Action::RegisterDirHook => {
            let changed = on_event::register(ctx).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::ApplyExclude => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = exclude::apply(git, ctx.project_dir()).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::ApplyGenerated(desired) => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = generated::apply(git, &desired).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::InstallHost { insp, target_dir } => {
            let host_name = insp.host.as_str();
            let dir = target_dir.as_deref().or(ctx.project_dir());
            let cwd = dir.unwrap_or_else(|| ctx.aigit_cwd());
            let res = hosts::install_host(&insp, dir, cwd, opts.global).map_err(|e| {
                let hint = match e.code.as_ref() {
                    "host_package_not_found" => {
                        Some("请使用包含 hosts/ 目录的完整安装包，或在 aigit 源码仓库中运行".into())
                    }
                    "bare_repo" => Some("请加 --global 安装到用户全局，或加 --skip agent".into()),
                    _ => Some(format!(
                        "请检查 {host_name} CLI 状态，修好后重跑 aigit setup 即可从这步继续"
                    )),
                };
                (e, hint)
            })?;
            if let (Some(git), Some(d)) = (&ctx.git, dir) {
                on_event::clear_alarm(&git.data_dir, d, host_name);
            }
            Ok(res)
        }
    }
}
