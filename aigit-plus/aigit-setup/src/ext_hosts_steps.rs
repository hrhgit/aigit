//! 额外宿主在 `setup` 各流程里的落点：安装/预演/卸载各是一步（一次批量调用底座），
//! `--check` 把每家映射成 `hosts[]` 的一项，`dir_connected` 给新目录补装；
//! `--host <id>` 只走这一步，不碰内置宿主、仓库插件和中心。

use crate::check::{HostCheck, HostDirCheck};
use crate::config::{self, SavedConfig};
use crate::ext_hosts::{self, Batch, Call, HostResult, Op, Scope};
use crate::on_event;
use crate::repo::{self, RepoContext};
use crate::steps::{RunMode, RunReport, StepRecord, StepStatus, hint_for_error};
use crate::{Error, Result};
use aigit_plugin_kit::git::Git;
use std::path::{Path, PathBuf};

const STEP_ID: &str = "extra-hosts";

/// 规划好的额外宿主一步：预演时已经问过底座（`call` 为空），实跑时留着这次调用。
pub(crate) struct ExtStep {
    pub record: StepRecord,
    pub call: Option<Call>,
}

/// 本次要处理的额外宿主：`--host` 指定一家，否则所有登记；没有登记且没指定时返回 `None`。
fn target(git: &Git, only: Option<&str>) -> Result<Option<(Vec<String>, Vec<String>)>> {
    if let Some(id) = only {
        ext_hosts::check_requested(git, id)?;
        return Ok(Some((vec![id.to_string()], vec![id.to_string()])));
    }
    let all = ext_hosts::registered(git)?;
    Ok((!all.is_empty()).then(|| (Vec::new(), all)))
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
    let Some(git) = &ctx.git else {
        return Ok(None);
    };
    let Some((hosts, expect)) = target(git, only)? else {
        return Ok(None);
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
    let command = format!(
        "aigit-agent host setup（{}，{}，{}）",
        op.as_str(),
        scope.as_str(),
        expect.join("、")
    );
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
        op,
        scope,
        dirs: dirs.to_vec(),
        hosts,
        expect,
        cwd: ctx.aigit_cwd().to_path_buf(),
    };
    if !dry_run {
        return Ok(Some(ExtStep {
            record: rec,
            call: Some(call),
        }));
    }
    match ext_hosts::call(&call) {
        Ok(batch) => {
            let failure = fill_record(&mut rec, &batch, op, remove);
            rec.status = if let Some((e, hint)) = failure {
                rec.error = Some(e.code.into_owned());
                rec.message = Some(e.message);
                rec.hint = hint;
                StepStatus::Blocked
            } else if batch.hosts.iter().any(HostResult::any_changed) {
                StepStatus::Planned
            } else {
                StepStatus::Skip
            };
        }
        Err(e) => {
            rec.status = StepStatus::Blocked;
            rec.hint = base_hint(&e, remove);
            rec.error = Some(e.code.into_owned());
            rec.message = Some(e.message);
        }
    }
    Ok(Some(ExtStep {
        record: rec,
        call: None,
    }))
}

/// 实跑这一步：结果逐家写进步骤记录；有一家失败就整步失败，其他家的结果照样留下
/// （`rec.changed` 照实记别家已做的改动）。办成的那几家清掉 `dir_connected` 记下的旧警报。
pub(crate) fn execute(
    call: &Call,
    ctx: &RepoContext,
    rec: &mut StepRecord,
) -> std::result::Result<(bool, Option<String>), (Error, Option<String>)> {
    let remove = call.op == Op::Remove;
    let batch = ext_hosts::call(call).map_err(|e| {
        let hint = base_hint(&e, remove);
        (e, hint)
    })?;
    if let Some(git) = &ctx.git {
        for h in batch.hosts.iter().filter(|h| h.ok) {
            for item in &h.items {
                on_event::clear_alarm(&git.data_dir, Path::new(&item.dir), &h.id);
            }
        }
    }
    let changed = batch.hosts.iter().any(HostResult::any_changed);
    if let Some(failure) = fill_record(rec, &batch, call.op, remove) {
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
    remove: bool,
) -> Option<(Error, Option<String>)> {
    let parts: Vec<String> = batch
        .hosts
        .iter()
        .map(|h| ext_hosts::describe(h, op))
        .collect();
    rec.note = (!parts.is_empty()).then(|| parts.join("；"));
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
    let verb = if remove { "setup --remove" } else { "setup" };
    let rerun = failed
        .iter()
        .map(|h| format!("aigit {verb} --host {}", h.id))
        .collect::<Vec<_>>()
        .join("、");
    let mut hint = format!("按上面的说明修好后重跑 {rerun}");
    if !op.read_only() {
        hint.push_str("（其余宿主已处理，不受影响）");
    }
    Some((Error::new("extra_host_failed", msg), Some(hint)))
}

fn base_hint(e: &Error, remove: bool) -> Option<String> {
    let rerun = if remove {
        "aigit setup --remove"
    } else {
        "aigit setup"
    };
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
) -> Result<RunReport> {
    let ctx = RepoContext::inspect(start)?;
    let Some(git) = &ctx.git else {
        return crate::err(
            "not_a_repo",
            format!("{} 不在 git 仓库里，没有额外宿主可处理", start.display()),
        );
    };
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
    finish_single(&mut report, step, &ctx);
    Ok(report)
}

fn finish_single(report: &mut RunReport, step: ExtStep, ctx: &RepoContext) {
    let mut rec = step.record;
    if let Some(call) = step.call {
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
    let Some((hosts, expect)) = target(git, only)? else {
        return Ok(Vec::new());
    };
    let scope = Scope::of(global);
    let call = Call {
        op: Op::Check,
        scope,
        dirs: dirs.to_vec(),
        hosts,
        expect: expect.clone(),
        cwd: ctx.aigit_cwd().to_path_buf(),
    };
    let results = match ext_hosts::call(&call) {
        Ok(batch) => batch.hosts,
        Err(e) => expect
            .iter()
            .map(|id| HostResult {
                id: id.clone(),
                ok: false,
                message: e.message.clone(),
                items: Vec::new(),
            })
            .collect(),
    };
    Ok(results.iter().map(|h| host_check(git, h, scope)).collect())
}

fn host_check(git: &Git, h: &HostResult, scope: Scope) -> HostCheck {
    let program = git
        .config_local(&format!("aigit-agent.host.{}.path", h.id))
        .ok()
        .flatten()
        .unwrap_or_default();
    let dirs: Vec<HostDirCheck> = h
        .items
        .iter()
        .map(|i| HostDirCheck {
            dir: i.dir.clone(),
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
            Some(format!("按说明修好后运行 aigit setup --host {}", h.id)),
        )
    } else if !installed {
        (
            Some(format!("尚未接入：{}", missing.join("、"))),
            Some(format!("运行 aigit setup --host {} 补齐", h.id)),
        )
    } else {
        (None, None)
    };
    HostCheck {
        name: h.id.clone(),
        program,
        package: None,
        supports_project: scope == Scope::Project,
        installed,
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
    let Some((hosts, expect)) = target(git, None)? else {
        return Ok(Vec::new());
    };
    let Some(cwd) = dirs.first() else {
        return Ok(Vec::new());
    };
    let call = Call {
        op: Op::Install,
        scope: Scope::Project,
        dirs: dirs.to_vec(),
        hosts,
        expect: expect.clone(),
        cwd: cwd.clone(),
    };
    Ok(match ext_hosts::call(&call) {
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
