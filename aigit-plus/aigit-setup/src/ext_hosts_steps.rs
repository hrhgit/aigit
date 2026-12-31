//! 额外宿主在 `setup` 各流程里的落点：安装/预演/卸载各是一步（按支持的范围批量调用 `aigit-agent`），
//! `--check` 把每家映射成 `hosts[]` 的一项，`dir_connected` 给新目录补装；
//! `--host <id>` 只处理指定宿主。

use crate::check::{HostCheck, HostDirCheck};
use crate::config::{self, SavedConfig};
use crate::ext_hosts::{self, Batch, Call, HostResult, Op, Scope};
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus, hint_for_error};
use crate::{Error, Result};
use crate::{ext_targets, on_event};
use aigit_host_kit::{Registry, path_key};
use aigit_plugin_kit::git::Git;
use std::path::{Path, PathBuf};

const STEP_ID: &str = "extra-hosts";
const NO_WORKDIR: &str =
    "没有工作目录，跳过项目级宿主；如需接入用户全局，请使用默认范围（或显式加 --global）";
const GLOBAL_PRE_RUN_AFFECTS: &str =
    "由外部宿主适配器自行管理（具体路径以适配器返回为准，可先用 --dry-run 预览）";

/// 规划好的额外宿主一步：预演时已经问过 `aigit-agent`（`call` 为空），实跑时留着这次调用。
pub(crate) struct ExtStep {
    pub record: StepRecord,
    pub call: Option<Call>,
}

/// 安装（`remove` 为假）或卸载（为真）这一步。`dry_run` 时立刻问 `aigit-agent` 只读的计划。
pub(crate) fn plan_step(
    ctx: &RepoContext,
    dirs: &[PathBuf],
    global: bool,
    remove: bool,
    dry_run: bool,
    only: Option<&str>,
) -> Result<Option<ExtStep>> {
    let registry = ctx
        .git
        .as_ref()
        .map(|git| Registry::read(git.command()))
        .transpose()?
        .unwrap_or_default();
    let op = match (remove, dry_run) {
        (false, false) => Op::Install,
        (false, true) => Op::Plan,
        (true, false) => Op::Remove,
        (true, true) => Op::RemovePlan,
    };
    let scope = Scope::of(global);
    let Some(call) = ext_targets::select(&registry, only, op, scope, dirs, ctx)? else {
        return Ok(None);
    };
    let kind = if remove {
        "extra_hosts_uninstall"
    } else {
        "extra_hosts"
    };
    let target = call.expect.join("、");
    let mut rec = StepRecord::simple(
        STEP_ID,
        kind,
        &target,
        StepStatus::Planned,
        format!(
            "aigit-agent host setup（{}，{}，{target}）",
            op.as_str(),
            scope.as_str()
        ),
    );
    if scope == Scope::Project
        && remove
        && call.expect.iter().all(|id| ext_targets::global_only(id))
    {
        rec.status = StepStatus::Skip;
        rec.note = Some("仅支持用户全局安装，本次项目范围不处理；如需卸载请去掉 --project".into());
        return Ok(Some(ExtStep {
            record: rec,
            call: None,
        }));
    }
    if scope == Scope::Project && dirs.is_empty() {
        rec.status = StepStatus::Skip;
        rec.note = Some(NO_WORKDIR.into());
        return Ok(Some(ExtStep {
            record: rec,
            call: None,
        }));
    }
    if !dry_run {
        if scope == Scope::Global {
            rec.affects = vec![GLOBAL_PRE_RUN_AFFECTS.into()];
        }
        return Ok(Some(ExtStep {
            record: rec,
            call: Some(call),
        }));
    }
    if let Some(git) = &ctx.git {
        apply_dry_run(&mut rec, &call, git);
    } else {
        rec.note = Some("建仓后预演并登记随包宿主".into());
    }
    Ok(Some(ExtStep {
        record: rec,
        call: None,
    }))
}

fn apply_dry_run(rec: &mut StepRecord, call: &Call, git: &Git) {
    let (op, scope, remove) = (call.op, call.scope, call.op == Op::RemovePlan);
    match ext_targets::run(call, git, rec) {
        Ok(batch) => {
            let failure = fill_record(rec, &batch, op, scope, remove);
            rec.status = if let Some((e, hint)) = failure {
                rec.error = Some(e.code.into_owned());
                rec.message = Some(e.message);
                rec.hint = hint;
                StepStatus::Blocked
            } else if call.dirs.is_empty()
                || batch
                    .hosts
                    .iter()
                    .any(|h| h.any_changed() || ext_targets::registers(call, h))
            {
                StepStatus::Planned
            } else {
                StepStatus::Skip
            };
        }
        Err(e) => {
            rec.status = StepStatus::Blocked;
            rec.affects.clear();
            rec.hint = base_hint(&e, scope, remove);
            rec.error = Some(e.code.into_owned());
            rec.message = Some(e.message);
        }
    }
}

/// 实跑这一步：结果逐家写进步骤记录；有一家失败就整步失败，其他家的结果照样留下
/// （`rec.changed` 照实记别家已做的改动）。办成的那几家清掉 `dir_connected` 记下的旧警报。
pub(crate) fn execute(
    call: &Call,
    ctx: &RepoContext,
    rec: &mut StepRecord,
) -> std::result::Result<(bool, Option<String>), (Error, Option<String>)> {
    let remove = call.op == Op::Remove;
    let scope = call.scope;
    let git = ctx.git.as_ref().expect("host setup requires git");
    let batch = ext_targets::run(call, git, rec).map_err(|e| {
        rec.affects.clear();
        let hint = base_hint(&e, scope, remove);
        (e, hint)
    })?;
    if scope == Scope::Project {
        for h in &batch.hosts {
            if h.ok && !ext_targets::global_only(&h.id) {
                for item in &h.items {
                    on_event::clear_alarm(&git.data_dir, Path::new(&item.dir), &h.id);
                }
            }
        }
    }
    let changed = rec.changed || batch.hosts.iter().any(HostResult::any_changed);
    if let Some(failure) = fill_record(rec, &batch, call.op, scope, remove) {
        rec.changed = changed;
        return Err(failure);
    }
    Ok((changed, rec.note.clone()))
}

/// 把各家结果挂到步骤上；有失败时给出合起来的错误和修法。
fn fill_record(
    rec: &mut StepRecord,
    batch: &Batch,
    op: Op,
    scope: Scope,
    remove: bool,
) -> Option<(Error, Option<String>)> {
    let parts: Vec<String> = batch
        .hosts
        .iter()
        .map(|h| {
            if h.ok && scope == Scope::Project && ext_targets::global_only(&h.id) {
                return format!("{}：{}", h.id, h.message);
            }
            let mut note = ext_hosts::describe(h, op);
            if h.ok && !h.message.is_empty() {
                note.push_str(&format!("（{}）", h.message));
            }
            note
        })
        .collect();
    rec.note = (!parts.is_empty()).then(|| parts.join("；"));
    rec.affects = step_affects(batch, scope);
    rec.extra_hosts = batch.hosts.clone();
    if batch.ok() {
        return None;
    }
    let failed: Vec<&HostResult> = batch.failed().collect();
    let msg = failed
        .iter()
        .map(|h| format!("额外宿主 {}：{}", h.id, h.message))
        .collect::<Vec<_>>()
        .join("；");
    let hint = failure_hint(&failed, op, scope, remove);
    Some((Error::new("extra_host_failed", msg), Some(hint)))
}

/// 汇总步骤的影响范围：优先使用适配器明确声明的 `affects`；
/// `--global` 下未返回路径的旧包/旧 `aigit-agent` 只如实说明范围，不凭空捏造路径。
fn step_affects(batch: &Batch, scope: Scope) -> Vec<String> {
    let ok_hosts: Vec<&HostResult> = batch.hosts.iter().filter(|h| h.ok).collect();
    if ok_hosts.is_empty() {
        return Vec::new();
    }
    let changed: Vec<&HostResult> = ok_hosts
        .iter()
        .copied()
        .filter(|h| h.any_changed())
        .collect();
    let active = if changed.is_empty() {
        &ok_hosts
    } else {
        &changed
    };
    let multi = batch.hosts.len() > 1;
    let mut out = Vec::new();
    for h in active {
        if !h.affects.is_empty() {
            for path in &h.affects {
                let entry = if multi {
                    format!("{}：{path}", h.id)
                } else {
                    path.clone()
                };
                if !out.contains(&entry) {
                    out.push(entry);
                }
            }
        } else if scope == Scope::Global {
            let entry = if multi {
                format!("{}：用户全局配置（未声明具体路径）", h.id)
            } else {
                format!("用户全局配置（{} 未声明具体路径）", h.id)
            };
            out.push(entry);
        }
    }
    out
}

fn setup_cmd(remove: bool, scope: Scope) -> &'static str {
    match (remove, scope) {
        (false, Scope::Project) => "setup --project",
        (false, Scope::Global) => "setup",
        (true, Scope::Project) => "setup --remove --project",
        (true, Scope::Global) => "setup --remove",
    }
}

fn failure_hint(failed: &[&HostResult], op: Op, scope: Scope, remove: bool) -> String {
    let verb = setup_cmd(remove, scope);
    let invalid_ids: Vec<&str> = failed
        .iter()
        .filter(|h| !ext_hosts::valid_id(&h.id))
        .map(|h| h.id.as_str())
        .collect();
    let mut hint = if invalid_ids.is_empty() {
        let rerun = failed
            .iter()
            .map(|h| format!("aigit {verb} --host {}", h.id))
            .collect::<Vec<_>>()
            .join("、");
        format!("按上面的说明修好后重跑 {rerun}")
    } else {
        let fix = invalid_config_fix(&invalid_ids);
        format!("{fix}，再运行 aigit {verb}")
    };
    if !op.read_only() {
        hint.push_str("（其余宿主已处理，不受影响）");
    }
    hint
}

fn invalid_config_fix(ids: &[&str]) -> String {
    let keys = ids
        .iter()
        .map(|id| path_key(id))
        .collect::<Vec<_>>()
        .join("、");
    format!("在本地 git 配置里移除或改名非法的额外宿主登记（{keys}）")
}

fn check_hint_for_id(id: &str, scope: Scope, missing_only: bool) -> String {
    let verb = setup_cmd(false, scope);
    if !ext_hosts::valid_id(id) {
        format!("{}，再运行 aigit {verb}", invalid_config_fix(&[id]))
    } else if missing_only {
        format!("运行 aigit {verb} --host {id} 补齐")
    } else {
        format!("按说明修好后运行 aigit {verb} --host {id}")
    }
}

fn base_hint(e: &Error, scope: Scope, remove: bool) -> Option<String> {
    let rerun = format!("aigit {}", setup_cmd(remove, scope));
    match e.code.as_ref() {
        "plugin_not_found" => hint_for_error("plugin_not_found", None, config::Role::Local),
        "host_setup_unsupported" | "host_setup_protocol" => Some(format!(
            "升级 aigit-agent 到支持额外宿主（host setup 协议 v1）的版本后重跑 {rerun}"
        )),
        _ => Some(format!("修好后重跑 {rerun}")),
    }
}

/// `aigit setup --host <id>` / `--remove --host <id>`（可加 `--dry-run`、`--global`）：只处理这一家额外宿主。
pub fn run_single(
    start: &Path,
    id: &str,
    global: bool,
    remove: bool,
    dry_run: bool,
    emit: &mut dyn FnMut(&str),
) -> Result<RunReport> {
    let ctx = RepoContext::inspect(start)?;
    if ctx.git.is_none() {
        return crate::err(
            "not_a_repo",
            format!("{} 不在 git 仓库里，没有额外宿主可处理", start.display()),
        );
    };
    repo::center_for_update(&ctx)?;
    let saved = SavedConfig::load_repo(&ctx, None)?;
    let resolved = config::resolve_at(
        &saved,
        None,
        config::FilterArgs::default(),
        Some(&ctx.start),
    )?;
    let mode = match (remove, dry_run) {
        (false, false) => RunMode::Setup,
        (false, true) => RunMode::DryRun,
        (true, false) => RunMode::Remove,
        (true, true) => RunMode::RemoveDryRun,
    };
    let mut report = RunReport::new(mode, resolved.role, global, resolved.plugins);
    let dirs = repo::list_workdirs(&ctx);
    let step = plan_step(&ctx, &dirs, global, remove, dry_run, Some(id))?
        .expect("指定 --host 时总有这一步");
    finish_single(&mut report, step, &ctx, global, emit);
    Ok(report)
}

fn finish_single(
    report: &mut RunReport,
    step: ExtStep,
    ctx: &RepoContext,
    global: bool,
    emit: &mut dyn FnMut(&str),
) {
    let mut rec = step.record;
    if let Some(call) = step.call {
        if global && !rec.affects.is_empty() {
            emit(&format!(
                "即将修改用户全局配置（{}）：{}",
                rec.target,
                rec.affects.join("、")
            ));
        }
        match execute(&call, ctx, &mut rec) {
            Ok((changed, _)) => {
                rec.status = StepStatus::Done;
                rec.changed = changed;
                report.changed = changed;
            }
            Err((e, hint)) => {
                report.changed = rec.changed;
                rec.status = StepStatus::Failed;
                rec.hint = hint.clone();
                rec.error = Some(e.code.to_string());
                rec.message = Some(e.message.clone());
                report.mark_failed(rec.id.clone(), &e.code, e.message, hint);
            }
        }
    } else if rec.status == StepStatus::Blocked {
        let code = rec.error.clone().unwrap_or_else(|| "blocked".into());
        let msg = rec.message.clone().unwrap_or_default();
        report.mark_failed(rec.id.clone(), &code, msg, rec.hint.clone());
    }
    report.steps.push(rec);
}

/// `--check`：每家额外宿主一项（`external: true`），`aigit-agent` 整体出错时每家都记失败。
pub(crate) fn check(
    ctx: &RepoContext,
    dirs: &[PathBuf],
    global: bool,
    only: Option<&str>,
    notices: &mut Vec<String>,
) -> Result<Vec<HostCheck>> {
    let Some(git) = &ctx.git else {
        return Ok(Vec::new());
    };
    let registry = Registry::read(git.command())?;
    let scope = Scope::of(global);
    let Some(mut call) = ext_targets::select(&registry, only, Op::Check, scope, dirs, ctx)? else {
        return Ok(Vec::new());
    };
    if scope == Scope::Project && dirs.is_empty() {
        notices.push(NO_WORKDIR.into());
        return Ok(Vec::new());
    }
    let mut checks = Vec::new();
    if let Some(probe) = ext_targets::take_global_probe(&mut call) {
        for result in checked_hosts(&probe, git) {
            let mut check = host_check(&registry, &result, scope);
            if check.installed && probe.candidates.contains_key(&result.id) {
                check.ok = false;
                check.problem = Some(format!("已全局安装，尚未登记 {}", path_key(&result.id)));
                check.hint = Some(check_hint_for_id(&result.id, scope, true));
            }
            checks.push(check);
        }
    }
    if !call.candidates.is_empty() {
        for id in call.candidates.keys() {
            let failure = HostResult::failed(id, format!("尚未登记 {}", path_key(id)));
            checks.push(host_check(&registry, &failure, scope));
        }
        call.expect.retain(|id| !call.candidates.contains_key(id));
        call.hosts.clone_from(&call.expect);
        call.candidates.clear();
    }
    if !call.expect.is_empty() {
        checks.extend(
            checked_hosts(&call, git)
                .iter()
                .map(|h| host_check(&registry, h, scope)),
        );
    }
    Ok(checks)
}

fn checked_hosts(call: &Call, git: &Git) -> Vec<HostResult> {
    match ext_hosts::call_with_git(call, Some(git)) {
        Ok(batch) => batch.hosts,
        Err(e) => call
            .expect
            .iter()
            .map(|id| HostResult::failed(id, e.message.clone()))
            .collect(),
    }
}

fn host_check(registry: &Registry, h: &HostResult, scope: Scope) -> HostCheck {
    let program = registry
        .path(&h.id)
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let probe = scope == Scope::Project && ext_targets::global_only(&h.id);
    let checked_scope = if probe { Scope::Global } else { scope };
    // 项目检查只豁免已成功核对、所有目录均未接入的仅全局宿主。
    let optional = probe && h.none_installed();
    let failed_probe = h.notices.iter().find(|notice| {
        matches!(
            notice.code.as_str(),
            "hook_check_failed" | "hook_trust_required"
        )
    });
    let dirs: Vec<HostDirCheck> = h
        .items
        .iter()
        .map(|i| HostDirCheck {
            dir: i.dir.clone(),
            active_scopes: i
                .installed
                .then_some(checked_scope.as_str())
                .into_iter()
                .collect(),
            installed: i.installed,
            outdated: false,
            ok: (i.installed || optional) && failed_probe.is_none(),
        })
        .collect();
    let missing: Vec<String> = dirs
        .iter()
        .filter(|d| !d.installed && !optional)
        .map(|d| d.dir.clone())
        .collect();
    let installed = h.all_installed();
    let any = installed || dirs.iter().any(|d| d.installed);
    let (problem, hint) = if !h.ok {
        (
            Some(h.message.clone()),
            Some(check_hint_for_id(&h.id, scope, false)),
        )
    } else if let Some(failure) = failed_probe {
        (Some(h.message.clone()), Some(failure.message.clone()))
    } else if !installed && !optional {
        let details: Vec<String> = h
            .items
            .iter()
            .filter(|item| !item.installed)
            .map(|item| match item.message.trim() {
                "" => item.dir.clone(),
                message => format!("{}（{message}）", item.dir),
            })
            .collect();
        let problem = format!("尚未接入：{}", details.join("、"));
        (Some(problem), Some(check_hint_for_id(&h.id, scope, true)))
    } else {
        (None, None)
    };
    HostCheck {
        name: h.id.clone(),
        program,
        package: None,
        supports_project: h.supports_project(checked_scope),
        installed,
        active_scopes: any.then_some(checked_scope.as_str()).into_iter().collect(),
        scope: if installed {
            Some(checked_scope.as_str().into())
        } else if any {
            Some("partial".into())
        } else {
            None
        },
        ok: (installed || optional) && failed_probe.is_none(),
        note: if optional {
            Some(ext_targets::global_hint(&h.id))
        } else {
            (h.ok && failed_probe.is_none() && !h.message.is_empty()).then(|| h.message.clone())
        },
        problem,
        hint,
        notices: h.notices.clone(),
        dirs,
        missing_dirs: missing,
        external: true,
    }
}

/// `dir_connected`：给新目录一次批量补装所有额外宿主，返回每家的结果（成功为 `None`，失败为原因）。
/// 没有登记时不起 `aigit-agent`；`aigit-agent` 整体出错时每家都记同一个原因。
pub(crate) fn connect_dirs(git: &Git, dirs: &[PathBuf]) -> Result<Vec<(String, Option<String>)>> {
    let Some(call) = ext_targets::for_new_dirs(&Registry::read(git.command())?, dirs) else {
        return Ok(Vec::new());
    };
    Ok(checked_hosts(&call, git)
        .into_iter()
        .map(|h| (h.id, (!h.ok).then_some(h.message)))
        .collect())
}

#[cfg(test)]
#[path = "ext_hosts_steps_tests.rs"]
mod tests;
