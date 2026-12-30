//! `aigit setup` 与 `--dry-run` 的编排与顺序执行（遇错即停、不回滚、可重跑补齐）。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::exclude;
use crate::ext_hosts_steps;
use crate::generated;
use crate::multi;
use crate::notices;
use crate::on_event;
use crate::owned_step;
use crate::parallel::map_parallel;
use crate::plan_steps::{
    append_stale_steps, make_config_step, make_dir_hook_step, make_exclude_step,
    make_generated_step, make_init_step, make_owned_step, make_plugin_install_step,
};
use crate::plugins;
use crate::remote::{self, MachineNamePlan};
use crate::remote_preflight;
use crate::repo::{self, RepoContext};
use crate::settings;
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus, hint_for_error};
use crate::{Error, Result};
use serde_json::Value;
use std::path::PathBuf;

/// `aigit setup` 的参数。
#[derive(Default)]
pub struct SetupOpts {
    pub start: PathBuf,
    pub role: Option<Role>,
    pub only: Option<Vec<String>>,
    pub skip: Option<Vec<String>>,
    pub no_only: bool,
    pub no_skip: bool,
    pub global: bool,
    pub dry_run: bool,
    pub repair: bool,
    pub main_branch: Option<String>,
    pub remote: Option<String>,
    pub multi: multi::Options,
    pub machine_name: Option<String>,
    /// `--host <id>`：只接入（或预演）这一家额外宿主。
    pub host: Option<String>,
}

pub(crate) enum Action {
    Init {
        main_branch: Option<String>,
        precheck: Option<repo::InitPrecheck>,
    },
    AddOriginRemote(String),
    SaveConfig,
    Settings,
    SetMachineName(String),
    UninstallPlugin(Plugin),
    Remove(crate::remove::RemoveAction),
    InstallPlugin(Plugin),
    RegisterDirHook,
    /// 按路径计划重写 `info/exclude` 标记块（为空即撤掉，已有文件照样保护）。
    ApplyExclude(Vec<String>),
    /// 清理旧版遗留的本地 `aigit-setup.generated` 键（绝不碰 `aigit.generated`）。
    ClearLegacyGenerated,
    /// 重算（或 `--repair` 补认领）这些工作目录的生成物清单。
    RefreshOwned {
        dirs: Vec<PathBuf>,
        repair: bool,
    },
    InstallMulti {
        remote_name: String,
        args: Vec<String>,
    },
    /// 一次批量调用 `aigit-agent` 处理额外宿主。
    ExtraHosts(crate::ext_hosts::Call),
}

pub(crate) struct PlannedStep {
    pub(crate) record: StepRecord,
    pub(crate) action: Option<Action>,
    pub(crate) disclose_global: bool,
}

struct SetupPlan {
    steps: Vec<PlannedStep>,
    test_status: Option<Value>,
    remote_name: Option<String>,
    machine_name: MachineNamePlan,
    center_machine: Option<String>,
}

#[derive(Default)]
pub(crate) struct ExecutionEffects {
    recheck_test: bool,
    multi_notices: Vec<String>,
}

/// 规划并执行（或仅预览 `--dry-run`）一次 `aigit setup`。
pub fn run_setup(opts: &SetupOpts, emit: &mut dyn FnMut(&str)) -> Result<RunReport> {
    if let Some(id) = &opts.host {
        return ext_hosts_steps::run_single(
            &opts.start,
            id,
            opts.global,
            false,
            opts.dry_run,
            emit,
        );
    }
    let mut ctx = RepoContext::inspect(&opts.start)?;
    let saved = SavedConfig::load_repo(&ctx, opts.main_branch.as_deref())?;
    let resolved = config::resolve_at(
        &saved,
        opts.role,
        config::FilterArgs {
            only: opts.only.as_deref(),
            skip: opts.skip.as_deref(),
            no_only: opts.no_only,
            no_skip: opts.no_skip,
        },
        Some(&ctx.start),
    )?;
    let mode = if opts.dry_run {
        RunMode::DryRun
    } else {
        RunMode::Setup
    };
    let mut report = RunReport::new(mode, resolved.role, opts.global, resolved.plugins.clone());
    report.only = resolved.only.clone();
    report.skip = resolved.skip.clone();
    report
        .notices
        .extend(settings::plugins::missing_text(&resolved.missing));
    let built = build_setup_plan(&ctx, &resolved, opts)?;
    report.remote = built.remote_name.clone();
    if opts.remote.is_some() || opts.machine_name.is_some() {
        report.machine_name = built.machine_name.effective.clone();
    }

    if opts.dry_run {
        finish_dry_run(&mut report, built.steps);
        attach_post_notices(
            &ctx,
            &resolved,
            opts,
            false,
            built.test_status.as_ref(),
            &built.machine_name,
            built.center_machine.as_deref(),
            &ExecutionEffects::default(),
            &mut report,
        );
        return Ok(report);
    }
    let effects = execute_setup_plan(&mut ctx, &resolved, opts, built.steps, &mut report, emit);
    attach_post_notices(
        &ctx,
        &resolved,
        opts,
        true,
        built.test_status.as_ref(),
        &built.machine_name,
        built.center_machine.as_deref(),
        &effects,
        &mut report,
    );
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn attach_post_notices(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    query_test: bool,
    cached_test_status: Option<&Value>,
    machine_name: &MachineNamePlan,
    center_machine: Option<&str>,
    effects: &ExecutionEffects,
    report: &mut RunReport,
) {
    if cfg.plugins.contains(&Plugin::Agent)
        && !(opts.dry_run && report.steps.iter().any(StepRecord::has_host_without_dirs))
    {
        let mut summary = notices::HostSummary::default();
        crate::check_extra::add_steps_to_summary(&report.steps, &mut summary, opts.global);
        if report.ok && (opts.global || !ctx.bare) && ctx.git.is_some() {
            summary.include_missing_bundled();
        }
        report.host_summary = Some(summary);
    }
    if (opts.remote.is_some() || opts.machine_name.is_some()) && report.ok {
        let mid = center_machine.map(str::to_string).or_else(|| {
            if machine_name.effective.is_none() {
                repo::inspect_center(ctx).machine
            } else {
                None
            }
        });
        report.notices.push(remote::format_machine_name_notice(
            machine_name,
            mid.as_deref(),
        ));
    }
    for n in &effects.multi_notices {
        report.notices.push(n.clone());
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
    let center = repo::center_for_update(ctx)?;
    let mut remote_plan = match opts.remote.as_deref() {
        Some(raw) => Some(remote::plan_remote(ctx, raw)?),
        None => None,
    };
    let mut machine_name = remote::plan_machine_name(ctx, opts.machine_name.as_deref())?;

    steps.push(make_init_step(ctx, &center, opts.main_branch.as_deref())?);
    if let Some(rp) = &mut remote_plan
        && let Some(step) = rp.step.take()
    {
        steps.push(step);
    }
    if let Some(step) = machine_name.step.take() {
        steps.push(step);
    }

    append_stale_steps(ctx, cfg, opts.dry_run, &mut steps)?;
    // Keep the previous managed list until all removals succeed. On an
    // interruption the next invocation must be able to plan them again.
    steps.push(make_config_step(cfg));
    if let Some(step) = settings::adopt::step(ctx, opts.main_branch.as_deref())? {
        steps.push(step);
    }

    let inspected: Vec<Result<plugins::PluginInspection>> = map_parallel(&cfg.plugins, |&plugin| {
        plugins::inspect_plugin_for(ctx, plugin, opts.repair)
    });
    let mut test_status: Option<Value> = None;
    for item in inspected {
        let insp = item?;
        if insp.plugin == Plugin::Test {
            test_status = insp.status.clone();
        }
        steps.push(make_plugin_install_step(&insp, opts.repair));
    }

    // 仓库设置和新工作目录都靠它收事件，装哪些插件都要登记。
    if !ctx.bare {
        steps.push(make_dir_hook_step(ctx, opts.repair)?);
    }
    if cfg.plugins.contains(&Plugin::Agent) {
        add_agent_steps(ctx, opts, &mut steps)?;
    }

    let remote_name = remote_plan.as_ref().map(|r| r.remote_name.clone());
    if let Some(ref rp) = remote_plan {
        let multi_insp = multi::inspect_multi(ctx, center.initialized)?;
        let plugin_will_change = steps.iter().any(|s| {
            matches!(
                s.record.kind.as_str(),
                "plugin_install" | "plugin_uninstall"
            ) && s.record.status == StepStatus::Planned
        });
        let force_resync = machine_name.will_change || plugin_will_change;
        let mut multi_step =
            multi::make_multi_install_step(&rp.remote_name, &multi_insp, force_resync, &opts.multi);
        let remote_blocked = steps
            .iter()
            .any(|s| s.record.id == "remote" && s.record.status == StepStatus::Blocked);
        if !remote_blocked
            && multi_step.record.status == StepStatus::Planned
            && let Some(block) =
                remote_preflight::check_remote_branch(ctx, &center, opts.main_branch.as_deref(), rp)
        {
            multi_step.record.status = StepStatus::Blocked;
            multi_step.record.error = Some(block.code.into());
            multi_step.record.message = Some(block.message);
            multi_step.record.hint = Some(block.hint);
            multi_step.action = None;
        }
        steps.push(multi_step);
    }

    Ok(SetupPlan {
        steps,
        test_status,
        remote_name,
        machine_name,
        center_machine: center.machine,
    })
}

/// 先核对既有路径、清理失效的归属记录，再按范围批量调用宿主适配器。
pub(crate) fn add_agent_steps(
    ctx: &RepoContext,
    opts: &SetupOpts,
    steps: &mut Vec<PlannedStep>,
) -> Result<()> {
    let global = opts.global;
    // 首次在普通目录运行时，init 会在宿主步骤执行前把此目录建成主检出。
    let workdirs = if ctx.git.is_none() {
        vec![ctx.start.clone()]
    } else {
        repo::list_workdirs(ctx)
    };
    let project = !ctx.bare && !global;
    let owned_step = if project {
        make_owned_step(&workdirs, opts.repair)?
    } else {
        None
    };
    let repair_will_adopt = opts.repair
        && owned_step
            .as_ref()
            .is_some_and(|s| s.record.status == StepStatus::Planned);
    if opts.repair
        && let Some(step) = owned_step
    {
        steps.push(step);
        if project {
            steps.push(make_exclude_step(
                ctx,
                generated::project_roots(&workdirs),
                repair_will_adopt,
            )?);
        }
        if let Some(step) = make_generated_step(ctx)? {
            steps.push(step);
        }
    } else {
        if project {
            steps.push(make_exclude_step(
                ctx,
                generated::project_roots(&workdirs),
                false,
            )?);
        }
        if let Some(step) = make_generated_step(ctx)? {
            steps.push(step);
        }
        if let Some(step) = owned_step {
            steps.push(step);
        }
    }
    let ext = ext_hosts_steps::plan_step(ctx, &workdirs, global, false, opts.dry_run, None)?;
    if let Some(ext) = ext {
        steps.push(PlannedStep {
            record: ext.record,
            action: ext.call.map(Action::ExtraHosts),
            disclose_global: global,
        });
    }
    Ok(())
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

pub(crate) fn execute_setup_plan(
    ctx: &mut RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    plan: Vec<PlannedStep>,
    report: &mut RunReport,
    emit: &mut dyn FnMut(&str),
) -> ExecutionEffects {
    if abort_on_preflight_block(&plan, report) {
        return ExecutionEffects::default();
    }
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
            Action::Init { .. } | Action::InstallPlugin(Plugin::Test) | Action::Settings => {
                effects.recheck_test = true;
            }
            _ => {}
        }
        match run_one_action(ctx, cfg, opts, action, &mut rec, &mut effects) {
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
                report.changed |= rec.changed; // 额外宿主一家失败时，别家可能已经改了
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

/// 远端前提或明确指定的程序已损坏时，先停下，避免部分配置生效。
fn abort_on_preflight_block(plan: &[PlannedStep], report: &mut RunReport) -> bool {
    let Some(blocker_idx) = plan.iter().position(|p| {
        p.record.status == StepStatus::Blocked
            && (matches!(p.record.id.as_str(), "remote" | "multi")
                || matches!(p.record.error.as_deref(), Some("config" | "format")))
    }) else {
        return false;
    };
    for (idx, planned) in plan.iter().enumerate() {
        let mut rec = planned.record.clone();
        if idx == blocker_idx {
            let code = rec.error.clone().unwrap_or_else(|| "blocked".into());
            let msg = rec
                .message
                .clone()
                .unwrap_or_else(|| "前置条件不满足".into());
            let hint = rec.hint.clone();
            rec.status = StepStatus::Failed;
            report.mark_failed(rec.id.clone(), &code, msg, hint);
        } else if rec.status != StepStatus::Skip {
            rec.status = StepStatus::NotRun;
            rec.error = None;
            rec.message = None;
            rec.hint = None;
        }
        report.steps.push(rec);
    }
    true
}

fn run_one_action(
    ctx: &mut RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    action: Action,
    rec: &mut StepRecord,
    effects: &mut ExecutionEffects,
) -> std::result::Result<(bool, Option<String>), (Error, Option<String>)> {
    match action {
        Action::Init {
            main_branch,
            precheck,
        } => {
            let val = repo::run_init(&opts.start, main_branch.as_deref())
                .map_err(|e| (e.clone(), hint_for_error(&e.code, None, cfg.role)))?;
            let Some(precheck) = precheck else {
                let changed = matches!(
                    val["main_hook"]["state"].as_str(),
                    Some("installed" | "upgraded")
                );
                let note = if changed {
                    "已更新主检出钩子"
                } else {
                    "主检出钩子无需更新"
                };
                return Ok((changed, Some(note.into())));
            };
            *ctx = RepoContext::inspect(&opts.start).map_err(|e| (e, None))?;
            let head_commit = ctx.git.as_ref().and_then(|g| {
                g.main_commit()
                    .ok()
                    .flatten()
                    .or_else(|| g.commit("HEAD").ok().flatten())
            });
            let note =
                repo::format_init_note(&precheck, val["main"].as_str(), head_commit.as_deref());
            Ok((true, note))
        }
        Action::AddOriginRemote(url) => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = remote::apply_add_origin(git, &url).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::SaveConfig => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = config::save(git, cfg).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::Settings => {
            let git = ctx
                .git
                .as_ref()
                .expect("repository settings require a repository");
            settings::adopt::from_setup(git, ctx.aigit_cwd())
                .map(|changed| (changed, None))
                .map_err(|e| (e, None))
        }
        Action::SetMachineName(name) => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = remote::apply_machine_name(git, &name).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::UninstallPlugin(plugin) => {
            let out = plugins::uninstall_plugin(ctx, plugin)
                .map_err(|e| (e.clone(), hint_for_error(&e.code, Some(plugin), cfg.role)))?;
            Ok((out.changed, out.note))
        }
        Action::Remove(action) => {
            crate::remove::execute(ctx, action, rec).map(|changed| (changed, None))
        }
        Action::InstallPlugin(plugin) => {
            let insp =
                plugins::inspect_plugin_for(ctx, plugin, opts.repair).map_err(|e| (e, None))?;
            if let Some(why) = insp.unsupported {
                return Ok((false, Some(format!("跳过：{why}"))));
            }
            let out = plugins::install_inspected(ctx, &insp, opts.repair).map_err(|e| {
                let hint =
                    hint_for_error(&e.code, Some(plugin), cfg.role).or_else(|| insp.hint.clone());
                (e, hint)
            })?;
            Ok((out.changed, out.note))
        }
        Action::RegisterDirHook => {
            let changed = on_event::register_for(ctx, opts.repair).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::ApplyExclude(roots) => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let (changed, plan) =
                exclude::apply(git, ctx.project_dir(), &roots).map_err(|e| (e, None))?;
            Ok((changed, plan.note()))
        }
        Action::ClearLegacyGenerated => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = generated::clear_legacy_managed(git).map_err(|e| (e, None))?;
            Ok((changed, None))
        }
        Action::RefreshOwned { dirs, repair } => {
            owned_step::run(&dirs, repair).map_err(|e| (e, None))
        }
        Action::InstallMulti { remote_name, args } => {
            let (out, notices) = multi::install_multi(ctx, &remote_name, &args)?;
            effects.multi_notices.extend(notices);
            Ok((out.changed, out.note))
        }
        Action::ExtraHosts(call) => ext_hosts_steps::execute(&call, ctx, rec),
    }
}
