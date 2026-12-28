//! 按随包宿主声明的安装范围选择 `aigit-agent` 请求。项目操作只读核对全局接入。

use crate::ext_hosts::{self, Batch, Call, HostResult, Op, Scope};
use crate::repo::RepoContext;
use crate::steps::StepRecord;
use crate::{Error, Result, platform, program};
use aigit_host_kit::{Bundled, Registry, path_key};
use aigit_plugin_kit::git::Git;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) fn global_only(id: &str) -> bool {
    Bundled::named(id).is_some_and(|h| !h.supports_project())
}

pub(crate) fn global_hint(id: &str) -> String {
    format!("仅支持用户全局安装，如需接入请运行 aigit setup --host {id}")
}

/// 已有登记（含坏登记）始终交给 `aigit-agent` 按原路径核对。预演和登记共用一次选定的候选路径。
pub(crate) fn select(
    registry: &Registry,
    only: Option<&str>,
    op: Op,
    scope: Scope,
    dirs: &[PathBuf],
    ctx: &RepoContext,
) -> Result<Option<Call>> {
    let mut expect = match only {
        Some(id) => {
            ext_hosts::validate_id(id)?;
            vec![id.to_string()]
        }
        None => registry.ids().to_vec(),
    };
    let mut candidates = BTreeMap::new();
    let remove = matches!(op, Op::Remove | Op::RemovePlan);
    if !remove {
        let agent = program::resolve_at(ctx.git.as_ref(), "agent", Some(&ctx.start))?;
        let agent_bin = agent.package_bin().map(Path::to_path_buf);
        let bin = agent_bin.or_else(|| {
            let own = program::self_bin_dir();
            if own.as_ref().is_some_and(|dir| {
                aigit_plugin_kit::platform::find_in_dir(dir, "aigit-agent").is_some()
            }) {
                own
            } else {
                agent
                    .selected()
                    .ok()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
                    .or(own)
            }
        });
        for host in Bundled::ALL {
            let name = host.adapter();
            let id = host.as_str();
            if only.is_some_and(|requested| requested != id)
                || registry.ids().iter().any(|registered| registered == id)
                || platform::find_program(id).is_none()
            {
                continue;
            }
            let Some(bin) = &bin else { continue };
            let path = aigit_plugin_kit::platform::find_in_dir(bin, name).ok_or_else(|| {
                Error::new(
                    "host_package_not_found",
                    format!("请在 {} 恢复随包宿主 {name}", bin.display()),
                )
            })?;
            candidates.insert(id.to_string(), path);
            if only.is_none() {
                expect.push(id.to_string());
            }
        }
    }
    if let Some(id) = only
        && !candidates.contains_key(id)
    {
        ext_hosts::check_requested(registry, id)?;
    }
    if expect.is_empty() {
        return Ok(None);
    }
    let hosts = if only.is_some() || !candidates.is_empty() {
        expect.clone()
    } else {
        Vec::new()
    };
    Ok(Some(Call {
        candidates,
        op,
        scope,
        dirs: dirs.to_vec(),
        hosts,
        expect,
        cwd: ctx.aigit_cwd().to_path_buf(),
    }))
}

/// `hosts: []` 表示所有登记。分批后明确列出宿主，空批次由调用方跳过。
pub(crate) fn take_global_probe(call: &mut Call) -> Option<Call> {
    if call.scope == Scope::Global {
        return None;
    }
    let ids: Vec<_> = call
        .expect
        .iter()
        .filter(|id| global_only(id))
        .cloned()
        .collect();
    if ids.is_empty() {
        return None;
    }
    call.expect.retain(|id| !global_only(id));
    call.hosts.clone_from(&call.expect);
    let candidates: BTreeMap<_, _> = ids
        .iter()
        .filter_map(|id| call.candidates.remove(id).map(|path| (id.clone(), path)))
        .collect();
    if matches!(call.op, Op::Remove | Op::RemovePlan) || call.dirs.is_empty() {
        return None;
    }
    Some(Call {
        op: if candidates.is_empty() {
            Op::Check
        } else {
            Op::Plan
        },
        scope: Scope::Global,
        hosts: ids.clone(),
        expect: ids,
        candidates,
        dirs: call.dirs.clone(),
        cwd: call.cwd.clone(),
    })
}

/// 新工作树复用仓库的全局登记，只向需要逐目录装卸的程序发送安装请求。
pub(crate) fn for_new_dirs(registry: &Registry, dirs: &[PathBuf]) -> Option<Call> {
    let cwd = dirs.first()?.clone();
    let expect: Vec<_> = registry
        .ids()
        .iter()
        .filter(|id| !global_only(id))
        .cloned()
        .collect();
    if expect.is_empty() {
        return None;
    }
    let hosts = if expect.len() == registry.ids().len() {
        Vec::new()
    } else {
        expect.clone()
    };
    Some(Call {
        op: Op::Install,
        scope: Scope::Project,
        dirs: dirs.to_vec(),
        hosts,
        expect,
        cwd,
        candidates: BTreeMap::new(),
    })
}

pub(crate) fn registers(call: &Call, h: &HostResult) -> bool {
    h.ok && call.candidates.contains_key(&h.id)
        && (call.scope == Scope::Global || !global_only(&h.id) || h.all_installed())
}

/// 实跑到这一步才预演候选，避免把早先观察到、后来已卸载的包登记到仓库。
pub(crate) fn run(request: &Call, git: &Git, rec: &mut StepRecord) -> Result<Batch> {
    let mut call = request.clone();
    let mut hosts = Vec::new();
    if let Some(probe) = take_global_probe(&mut call) {
        let batch = ext_hosts::call_with_git(&probe, Some(git))?;
        for mut h in batch.hosts {
            // global plan 的 changed 和 affects 指全局安装，不是这次项目操作。
            h.affects.clear();
            for item in &mut h.items {
                item.changed = false;
            }
            if h.none_installed() {
                h.message = global_hint(&h.id);
            }
            if registers(request, &h) {
                h.affects.push(format!(".git/config ({})", path_key(&h.id)));
                register(request, &h.id, git, rec)?;
            }
            hosts.push(h);
        }
    }
    let mut added_candidates: Vec<String> = Vec::new();
    let prev_changed = rec.changed;
    if !call.candidates.is_empty() && call.op == Op::Install {
        for (id, path) in &call.candidates {
            if let Err(err) = stage_register(id, path, git) {
                rollback_registrations(&added_candidates, git);
                return Err(err);
            }
            added_candidates.push(id.clone());
        }
        call.candidates.clear();
    }
    if !call.expect.is_empty() {
        let batch = match ext_hosts::call_with_git(&call, Some(git)) {
            Ok(batch) => batch,
            Err(err) => {
                rollback_registrations(&added_candidates, git);
                rec.changed = prev_changed;
                return Err(err);
            }
        };
        if !added_candidates.is_empty() {
            let mut kept_any = false;
            for id in &added_candidates {
                let host = batch.hosts.iter().find(|h| &h.id == id);
                let preflight_failed = host.is_none_or(HostResult::failed_before_write);
                if preflight_failed {
                    let _ = git.unset_local_config(&path_key(id));
                } else {
                    let key = path_key(id);
                    let value = request.candidates[id].to_string_lossy();
                    rec.command.push_str(&format!("，登记 {key} = {value}"));
                    kept_any = true;
                }
            }
            rec.changed = prev_changed || kept_any;
        }
        if call.op == Op::Plan {
            for h in batch.hosts.iter().filter(|h| registers(request, h)) {
                register(request, &h.id, git, rec)?;
            }
        }
        hosts.extend(batch.hosts);
    }
    Ok(Batch { hosts })
}

fn stage_register(id: &str, path: &Path, git: &Git) -> Result<()> {
    let key = path_key(id);
    let value = path
        .to_str()
        .ok_or_else(|| Error::new("config", "宿主路径必须是 UTF-8"))?;
    if !git.config_local_all(&key)?.is_empty() {
        return crate::err("config", format!("{key} 已有登记，请重试"));
    }
    git.checked(&["config", "--local", "--add", &key, value])?;
    Ok(())
}

fn rollback_registrations(ids: &[String], git: &Git) {
    for id in ids {
        let _ = git.unset_local_config(&path_key(id));
    }
}

fn register(call: &Call, id: &str, git: &Git, rec: &mut StepRecord) -> Result<()> {
    let key = path_key(id);
    let path = &call.candidates[id];
    let value = path
        .to_str()
        .ok_or_else(|| Error::new("config", "宿主路径必须是 UTF-8"))?;
    rec.command.push_str(&format!("，登记 {key} = {value}"));
    if call.op == Op::Plan {
        return Ok(());
    }
    if !git.config_local_all(&key)?.is_empty() {
        return crate::err("config", format!("{key} 已有登记，请重试"));
    }
    git.checked(&["config", "--local", "--add", &key, value])?;
    rec.changed = true;
    Ok(())
}
