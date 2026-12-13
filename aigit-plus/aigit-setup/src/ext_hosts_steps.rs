//! 额外宿主在 `setup` 各流程里的落点：安装/预演/卸载各是一步（一次批量调用底座），
//! `--check` 把每家映射成 `hosts[]` 的一项，`dir_connected` 给新目录补装；
//! `--host <id>` 只走这一步，不碰内置宿主、仓库插件和中心。

use crate::check::{HostCheck, HostDirCheck};
use crate::config::{self, SavedConfig};
use crate::ext_hosts::{self, Batch, Call, HostResult, IdKind, Op, Scope};
use crate::on_event;
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus, hint_for_error};
use crate::{Error, Result};
use aigit_host_kit::{Bundled, Registry, path_key};
use aigit_plugin_kit::git::Git;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const STEP_ID: &str = "extra-hosts";
const GLOBAL_PRE_RUN_AFFECTS: &str =
    "由外部宿主适配器自行管理（具体路径以适配器返回为准，可先用 --dry-run 预览）";

/// 规划好的额外宿主一步：预演时已经问过底座（`call` 为空），实跑时留着这次调用。
pub(crate) struct ExtStep {
    pub record: StepRecord,
    pub call: Option<Call>,
}

/// 本次要处理的额外宿主：`--host` 指定一家，否则所有登记；没有登记且没指定时返回 `None`。
fn target(registry: &Registry, only: Option<&str>) -> Result<Option<(Vec<String>, Vec<String>)>> {
    if let Some(id) = only {
        ext_hosts::check_requested(registry, id)?;
        return Ok(Some((vec![id.to_string()], vec![id.to_string()])));
    }
    let all = registry.ids();
    Ok((!all.is_empty()).then(|| (Vec::new(), all.to_vec())))
}

/// 安装（`remove` 为假）或卸载（为真）这一步。`dry_run` 时立刻问底座只读的计划。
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
    let mut candidates = BTreeMap::new();
    if !remove && let Some(bin) = crate::program::self_bin_dir() {
        for host in Bundled::ALL {
            let Some(name) = host.adapter() else { continue };
            let id = host.as_str();
            if only.is_some_and(|requested| requested != id)
                || registry.ids().iter().any(|registered| registered == id)
                || crate::platform::find_program(id).is_none()
            {
                continue;
            }
            let path = aigit_plugin_kit::platform::find_in_dir(&bin, name).ok_or_else(|| {
                Error::new(
                    "host_package_not_found",
                    format!("请在 {} 恢复随包宿主 {name}", bin.display()),
                )
            })?;
            candidates.insert(id.to_string(), path);
        }
    }
    let (hosts, expect) = if candidates.is_empty() {
        let Some(targets) = target(&registry, only)? else {
            return Ok(None);
        };
        targets
    } else {
        let mut ids = if only.is_none() {
            registry.ids().to_vec()
        } else {
            Vec::new()
        };
        ids.extend(candidates.keys().cloned());
        (ids.clone(), ids)
    };
    let op = match (remove, dry_run) {
        (false, false) => Op::Install,
        (false, true) => Op::Plan,
        (true, false) => Op::Remove,
        (true, true) => Op::RemovePlan,
    };
    let scope = Scope::of(global);
    let kind = if remove {
        "extra_hosts_uninstall"
    } else {
        "extra_hosts"
    };
    let mut command = format!(
        "aigit-agent host setup（{}，{}，{}）",
        op.as_str(),
        scope.as_str(),
        expect.join("、")
    );
    for (id, path) in &candidates {
        command.push_str(&format!("，登记 {} = {}", path_key(id), path.display()));
    }
    let mut rec = StepRecord::simple(
        STEP_ID,
        kind,
        expect.join("、"),
        StepStatus::Planned,
        command,
    );
    if scope == Scope::Project && dirs.is_empty() {
        rec.status = StepStatus::Skip;
        rec.note = Some("没有工作目录，跳过额外宿主（如需接入用户全局请加 --global）".into());
        return Ok(Some(ExtStep {
            record: rec,
            call: None,
        }));
    }
    let call = Call {
        candidates,
        op,
        scope,
        dirs: dirs.to_vec(),
        hosts,
        expect,
        cwd: ctx.aigit_cwd().to_path_buf(),
    };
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
        apply_dry_run(&mut rec, &call, git, op, scope, remove);
    } else {
        rec.note = Some("建仓后预演并登记随包宿主".into());
    }
    Ok(Some(ExtStep {
        record: rec,
        call: None,
    }))
}

fn apply_dry_run(rec: &mut StepRecord, call: &Call, git: &Git, op: Op, scope: Scope, remove: bool) {
    match ext_hosts::call_with_git(call, Some(git)) {
        Ok(batch) => {
            let failure = fill_record(rec, &batch, op, scope, remove);
            rec.status = if let Some((e, hint)) = failure {
                rec.error = Some(e.code.into_owned());
                rec.message = Some(e.message);
                rec.hint = hint;
                StepStatus::Blocked
            } else if !call.candidates.is_empty() || batch.hosts.iter().any(HostResult::any_changed)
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
    let mut call = call.clone();
    if !call.candidates.is_empty() {
        let git = ctx.git.as_ref().expect("host registration requires git");
        let ids: Vec<_> = call.candidates.keys().cloned().collect();
        let preview = Call {
            op: Op::Plan,
            hosts: ids.clone(),
            expect: ids,
            ..call.clone()
        };
        let batch = ext_hosts::call_with_git(&preview, Some(git)).map_err(|e| (e, None))?;
        if let Some(failure) = fill_record(rec, &batch, Op::Plan, scope, false) {
            return Err(failure);
        }
        for (id, path) in std::mem::take(&mut call.candidates) {
            let key = path_key(&id);
            let value = path
                .to_str()
                .ok_or_else(|| (Error::new("config", "宿主路径必须是 UTF-8"), None))?;
            if !git
                .config_local_all(&key)
                .map_err(|e| (e, None))?
                .is_empty()
            {
                return Err((
                    Error::new("config", format!("{key} 已有登记，请重试")),
                    None,
                ));
            }
            git.checked(&["config", "--local", "--add", &key, value])
                .map_err(|e| (e, None))?;
            rec.changed = true;
        }
    }
    let batch = ext_hosts::call_with_git(&call, ctx.git.as_ref()).map_err(|e| {
        rec.affects.clear();
        let hint = base_hint(&e, scope, remove);
        (e, hint)
    })?;
    if let Some(git) = &ctx.git {
        for h in batch.hosts.iter().filter(|h| h.ok) {
            for item in &h.items {
                on_event::clear_alarm(&git.data_dir, Path::new(&item.dir), &h.id);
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
        .map(|h| ext_hosts::describe(h, op))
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
/// `--global` 下未返回路径的旧包/旧底座只如实说明范围，不凭空捏造路径。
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
        (false, Scope::Project) => "setup",
        (false, Scope::Global) => "setup --global",
        (true, Scope::Project) => "setup --remove",
        (true, Scope::Global) => "setup --remove --global",
    }
}

fn failure_hint(failed: &[&HostResult], op: Op, scope: Scope, remove: bool) -> String {
    let verb = setup_cmd(remove, scope);
    let mut valid_ids: Vec<&str> = Vec::new();
    let mut builtin_ids: Vec<&str> = Vec::new();
    let mut has_invalid = false;
    for h in failed {
        match ext_hosts::classify_id(&h.id) {
            IdKind::Valid => valid_ids.push(&h.id),
            IdKind::Builtin => builtin_ids.push(&h.id),
            IdKind::Invalid => has_invalid = true,
        }
    }
    let mut hint = if builtin_ids.is_empty() && !has_invalid {
        let rerun = valid_ids
            .iter()
            .map(|id| format!("aigit {verb} --host {id}"))
            .collect::<Vec<_>>()
            .join("、");
        format!("按上面的说明修好后重跑 {rerun}")
    } else {
        let fix_cfg = invalid_config_fix(&builtin_ids, has_invalid);
        if valid_ids.is_empty() {
            format!("{fix_cfg}，再重跑 aigit {verb}")
        } else {
            format!("{fix_cfg}，并按上面的说明修好其余宿主后重跑 aigit {verb}")
        }
    };
    if !op.read_only() {
        hint.push_str("（其余宿主已处理，不受影响）");
    }
    hint
}

fn invalid_config_fix(builtin_ids: &[&str], has_invalid: bool) -> String {
    match (builtin_ids.is_empty(), has_invalid) {
        (false, false) => {
            let keys = builtin_ids
                .iter()
                .map(|id| path_key(id))
                .collect::<Vec<_>>()
                .join("、");
            format!("在本地 git 配置里移除或改名与内置宿主同名的登记（{keys}）")
        }
        (true, true) => {
            "在本地 git 配置里移除或改名非法的额外宿主登记（aigit-agent.host.<id>.path）".into()
        }
        (false, true) => {
            "在本地 git 配置里移除或改名非法或与内置宿主同名的额外宿主登记（aigit-agent.host.<id>.path）"
                .into()
        }
        (true, false) => unreachable!("called only when invalid or builtin id exists"),
    }
}

fn check_hint_for_id(id: &str, scope: Scope, missing_only: bool) -> String {
    let verb = setup_cmd(false, scope);
    match ext_hosts::classify_id(id) {
        IdKind::Valid if missing_only => format!("运行 aigit {verb} --host {id} 补齐"),
        IdKind::Valid => format!("按说明修好后运行 aigit {verb} --host {id}"),
        IdKind::Builtin => format!("{}，再运行 aigit {verb}", invalid_config_fix(&[id], false)),
        IdKind::Invalid => format!("{}，再运行 aigit {verb}", invalid_config_fix(&[], true)),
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
    let Some(git) = &ctx.git else {
        return crate::err(
            "not_a_repo",
            format!("{} 不在 git 仓库里，没有额外宿主可处理", start.display()),
        );
    };
    repo::center_for_update(&ctx)?;
    let saved = SavedConfig::load(Some(git))?;
    let resolved = config::resolve(&saved, None, config::FilterArgs::default())?;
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

/// `--check`：每家额外宿主一项（`external: true`），底座整体出错时每家都记失败。
pub(crate) fn check(
    ctx: &RepoContext,
    dirs: &[PathBuf],
    global: bool,
    only: Option<&str>,
) -> Result<Vec<HostCheck>> {
    let Some(git) = &ctx.git else {
        return Ok(Vec::new());
    };
    let registry = Registry::read(git.command())?;
    let scope = Scope::of(global);
    let mut checks = Vec::new();
    for host in Bundled::ALL {
        let id = host.as_str();
        if host.adapter().is_some()
            && only.is_none_or(|requested| requested == id)
            && !registry.ids().iter().any(|registered| registered == id)
            && crate::platform::find_program(id).is_some()
        {
            let failure = HostResult::failed(
                id,
                format!("尚未登记 {}，请运行 aigit setup --host {id}", path_key(id)),
            );
            checks.push(host_check(&registry, &failure, scope));
        }
    }
    if only.is_some() && !checks.is_empty() {
        return Ok(checks);
    }
    let Some((hosts, expect)) = target(&registry, only)? else {
        return Ok(checks);
    };
    let call = Call {
        candidates: BTreeMap::new(),
        op: Op::Check,
        scope,
        dirs: dirs.to_vec(),
        hosts,
        expect: expect.clone(),
        cwd: ctx.aigit_cwd().to_path_buf(),
    };
    let results = match ext_hosts::call_with_git(&call, Some(git)) {
        Ok(batch) => batch.hosts,
        Err(e) => expect
            .iter()
            .map(|id| HostResult::failed(id, e.message.clone()))
            .collect(),
    };
    checks.extend(
        results
            .iter()
            .map(|host| host_check(&registry, host, scope)),
    );
    Ok(checks)
}

fn host_check(registry: &Registry, h: &HostResult, scope: Scope) -> HostCheck {
    let program = registry
        .path(&h.id)
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let dirs: Vec<HostDirCheck> = h
        .items
        .iter()
        .map(|i| HostDirCheck {
            dir: i.dir.clone(),
            active_scopes: i.installed.then_some(scope.as_str()).into_iter().collect(),
            installed: i.installed,
            outdated: false,
            ok: i.installed,
        })
        .collect();
    let missing: Vec<String> = dirs
        .iter()
        .filter(|d| !d.ok)
        .map(|d| d.dir.clone())
        .collect();
    let installed = h.all_installed();
    let any = dirs.iter().any(|d| d.ok);
    let (problem, hint) = if !h.ok {
        (
            Some(h.message.clone()),
            Some(check_hint_for_id(&h.id, scope, false)),
        )
    } else if !installed {
        (
            Some(format!("尚未接入：{}", missing.join("、"))),
            Some(check_hint_for_id(&h.id, scope, true)),
        )
    } else {
        (None, None)
    };
    HostCheck {
        name: h.id.clone(),
        program,
        package: None,
        supports_project: h.supports_project(scope),
        installed,
        active_scopes: any.then_some(scope.as_str()).into_iter().collect(),
        scope: if installed {
            Some(scope.as_str().into())
        } else if any {
            Some("partial".into())
        } else {
            None
        },
        ok: installed,
        note: (h.ok && !h.message.is_empty()).then(|| h.message.clone()),
        problem,
        hint,
        dirs,
        missing_dirs: missing,
        external: true,
    }
}

/// `dir_connected`：给新目录一次批量补装所有额外宿主，返回每家的结果（成功为 `None`，失败为原因）。
/// 没有登记时不起底座；底座整体出错时每家都记同一个原因。
pub(crate) fn connect_dirs(git: &Git, dirs: &[PathBuf]) -> Result<Vec<(String, Option<String>)>> {
    let Some((hosts, expect)) = target(&Registry::read(git.command())?, None)? else {
        return Ok(Vec::new());
    };
    let Some(cwd) = dirs.first() else {
        return Ok(Vec::new());
    };
    let call = Call {
        candidates: BTreeMap::new(),
        op: Op::Install,
        scope: Scope::Project,
        dirs: dirs.to_vec(),
        hosts,
        expect: expect.clone(),
        cwd: cwd.clone(),
    };
    Ok(match ext_hosts::call_with_git(&call, Some(git)) {
        Ok(batch) => batch
            .hosts
            .into_iter()
            .map(|h| (h.id, (!h.ok).then_some(h.message)))
            .collect(),
        Err(e) => expect
            .into_iter()
            .map(|id| (id, Some(e.message.clone())))
            .collect(),
    })
}

#[cfg(test)]
#[path = "ext_hosts_steps_tests.rs"]
mod tests;
