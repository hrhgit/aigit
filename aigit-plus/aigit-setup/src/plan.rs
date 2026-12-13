//! `aigit setup` 与 `--dry-run` 的编排与顺序执行（遇错即停、不回滚、可重跑补齐）。

use crate::config::{self, Plugin, ResolvedConfig, Role, SavedConfig};
use crate::exclude;
use crate::ext_hosts_steps;
use crate::generated;
use crate::hosts::{self, Host, HostInspection, HostReport};
use crate::multi;
use crate::notices;
use crate::on_event;
use crate::owned_step;
use crate::parallel::map_parallel;
use crate::plan_steps::{
    add_host_install_steps, append_stale_steps, make_config_step, make_dir_hook_step,
    make_exclude_step, make_generated_step, make_init_step, make_owned_step,
    make_plugin_install_step,
};
use crate::plugins;
use crate::remote::{self, MachineNamePlan};
use crate::remote_preflight;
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
    pub no_only: bool,
    pub no_skip: bool,
    pub global: bool,
    pub dry_run: bool,
    pub main_branch: Option<String>,
    pub remote: Option<String>,
    pub machine_name: Option<String>,
    /// `--host <id>`：只接入（或预演）这一家额外宿主。
    pub host: Option<String>,
}

pub(crate) enum Action {
    Init {
        main_branch: Option<String>,
        precheck: repo::InitPrecheck,
    },
    AddOriginRemote(String),
    SaveConfig,
    SetMachineName(String),
    UninstallPlugin(Plugin),
    Remove(crate::remove::RemoveAction),
    RemoveGenerated,
    InstallPlugin(Plugin),
    RegisterDirHook,
    /// 按路径计划重写 `info/exclude` 标记块（为空即撤掉，已有文件照样保护）。
    ApplyExclude(Vec<String>),
    /// 重算这些工作目录的生成物清单。
    RefreshOwned(Vec<PathBuf>),
    InstallHost {
        insp: Box<HostInspection>,
        target_dir: Option<PathBuf>,
    },
    InstallMulti {
        remote_name: String,
    },
    /// 一次批量调用底座处理额外宿主。
    ExtraHosts(crate::ext_hosts::Call),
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
    remote_name: Option<String>,
    machine_name: MachineNamePlan,
    center_machine: Option<String>,
}

#[derive(Default)]
struct ExecutionEffects {
    touched_hosts: Vec<(Host, Option<PathBuf>)>,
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
    let saved = SavedConfig::load(ctx.git.as_ref())?;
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
    let mode = if opts.dry_run {
        RunMode::DryRun
    } else {
        RunMode::Setup
    };
    let mut report = RunReport::new(mode, resolved.role, opts.global, resolved.plugins.clone());
    report.only = resolved.only.clone();
    report.skip = resolved.skip.clone();
    let mut built = build_setup_plan(&ctx, &resolved, opts)?;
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
            &built.workdirs,
            &mut built.host_scan,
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
        &built.workdirs,
        &mut built.host_scan,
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
    workdirs: &[PathBuf],
    host_scan: &mut [HostReport],
    cached_test_status: Option<&Value>,
    machine_name: &MachineNamePlan,
    center_machine: Option<&str>,
    effects: &ExecutionEffects,
    report: &mut RunReport,
) {
    let global = opts.global;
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
        let mut summary = notices::summarize_hosts_from_scan(host_scan, workdirs, global);
        crate::check_extra::add_steps_to_summary(&report.steps, &mut summary);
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

    let init_precheck = repo::inspect_init_precheck(ctx, opts.main_branch.as_deref());
    steps.push(make_init_step(
        &center,
        &init_precheck,
        opts.main_branch.as_deref(),
    ));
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

    let (workdirs, host_scan) = if cfg.plugins.contains(&Plugin::Agent) {
        add_agent_steps(ctx, cfg, opts, &mut steps)?
    } else {
        (Vec::new(), Vec::new())
    };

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
            multi::make_multi_install_step(&rp.remote_name, &multi_insp, force_resync);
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
        workdirs,
        host_scan,
        test_status,
        remote_name,
        machine_name,
        center_machine: center.machine,
    })
}

/// 管 `agent` 时的宿主相关步骤：一次扫描得出路径计划，先写精确忽略行、撤回旧版
/// `aigit.generated` 可证明条目、再装宿主 hook，最后核对生成物清单。返回本次的工作目录与扫描结果。
fn add_agent_steps(
    ctx: &RepoContext,
    cfg: &ResolvedConfig,
    opts: &SetupOpts,
    steps: &mut Vec<PlannedStep>,
) -> Result<(Vec<PathBuf>, Vec<HostReport>)> {
    let global = opts.global;
    let workdirs = repo::list_workdirs(ctx);
    let scan = hosts::scan_all(&workdirs, ctx.project_dir(), &cfg.dsh_profiles, !global);
    let project = !ctx.bare && !global;
    if !ctx.bare {
        steps.push(make_dir_hook_step(ctx)?);
    }
    if project {
        // 先忽略要装的精确路径，再装宿主，生成物出现时就不会被当成未跟踪文件发布出去。
        let roots = generated::project_roots(ctx, &cfg.plugins, &scan, &workdirs);
        steps.push(make_exclude_step(ctx, roots)?);
    }
    if let Some(step) = make_generated_step(ctx)? {
        steps.push(step);
    }
    add_host_install_steps(ctx, &workdirs, &scan, global, steps);
    if project {
        let installing = steps
            .iter()
            .any(|s| s.record.kind == "host_install" && s.record.status == StepStatus::Planned);
        if let Some(step) = make_owned_step(&workdirs, installing) {
            steps.push(step);
        }
    }
    // 额外宿主的文件归属由各自子插件负责，不进上面的忽略、登记与清单；放在最后，失败不挡内置宿主。
    if let Some(ext) =
        ext_hosts_steps::plan_step(ctx, &workdirs, global, false, opts.dry_run, None)?
    {
        steps.push(PlannedStep {
            record: ext.record,
            action: ext.call.map(Action::ExtraHosts),
            disclose_global: global,
        });
    }
    Ok((workdirs, scan))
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
                || p.record.error.as_deref() == Some("config"))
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
        Action::RemoveGenerated => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let changed = generated::remove(git).map_err(|e| (e, None))?;
            let unowned = generated::unowned_host_patterns(git).map_err(|e| (e, None))?;
            Ok((changed, generated::unowned_note(&unowned)))
        }
        Action::InstallPlugin(plugin) => {
            let insp = plugins::inspect_plugin(ctx, plugin).map_err(|e| (e, None))?;
            let out = plugins::install_plugin(ctx, plugin).map_err(|e| {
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
        Action::ApplyExclude(roots) => {
            let git = ctx
                .git
                .as_ref()
                .ok_or_else(|| (Error::new("not_a_repo", "找不到 git 仓库"), None))?;
            let (changed, plan) =
                exclude::apply(git, ctx.project_dir(), &roots).map_err(|e| (e, None))?;
            Ok((changed, plan.note()))
        }
        Action::RefreshOwned(dirs) => owned_step::run(&dirs).map_err(|e| (e, None)),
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
        Action::InstallMulti { remote_name } => {
            let (out, notices) = multi::install_multi(ctx, &remote_name)?;
            effects.multi_notices.extend(notices);
            Ok((out.changed, out.note))
        }
        Action::ExtraHosts(call) => ext_hosts_steps::execute(&call, ctx, rec),
    }
}
