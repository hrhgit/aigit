//! Repository-local host adapters. Selection never starts the selected program.

mod direct;
mod hook;
mod inproc;
mod launch;
mod process;
mod setup;
mod wake;

pub(crate) use direct::{Delivery, SessionMessage};
pub use direct::{queue, steer};
pub use hook::serve;
pub use inproc::run_bundled_hook;
pub(crate) use launch::{
    launch_plan, models, quota, recent, recent_batch, recent_marker, stop_reason,
};
pub(crate) use process::query;
pub use process::{InvokeError, invoke};
pub use setup::setup;
pub(crate) use wake::adapter;

use aigit_host_kit::{Bundled, IdKind, Registry, check_program, classify_id};
use aigit_plugin_kit::git;
use std::path::{Path, PathBuf};

/// Resolve exactly one explicit local registration, without invoking an adapter or searching PATH.
pub fn selected(cwd: &Path, id: &str) -> Result<PathBuf, String> {
    Registry::read(git::command(cwd))
        .map_err(|e| e.message)?
        .program(id)
}

/// Resolve an adapter program for runtime hook/wake dispatch using `config-cache.json`
/// (0 `git config` spawns on warm hits) and falling back to a sibling bundled adapter
/// when a bundled host has no explicit per-repo registration.
pub(crate) fn selected_cached(cwd: &Path, id: &str) -> Result<PathBuf, String> {
    if classify_id(id) == IdKind::Invalid {
        return Err(format!("宿主名 {id:?} 无效，请使用 [a-z][a-z0-9-]{{0,47}}"));
    }
    let registry = crate::core::config_cache::read_local_hosts(cwd)?;
    registered_or_bundled(&registry, id)
}

fn registered_or_bundled(registry: &Registry, id: &str) -> Result<PathBuf, String> {
    match registry.entry(id) {
        Some(Ok(path)) => {
            check_program(path)?;
            Ok(path.to_path_buf())
        }
        Some(Err(msg)) => Err(msg.to_owned()),
        None => match Bundled::named(id) {
            Some(bundled) => bundled.program(),
            None => registry.program(id),
        },
    }
}

/// Lightweight probes of the same registered/bundled programs used for hooks.
pub(crate) fn current_sessions(cwd: &Path) -> Vec<(String, serde_json::Value)> {
    let registry = crate::core::config_cache::read_local_hosts(cwd).unwrap_or_default();
    let ids: std::collections::BTreeSet<_> = registry
        .ids()
        .iter()
        .map(String::as_str)
        .chain(crate::hosts::names())
        .collect();
    ids.into_iter()
        .filter(|id| classify_id(id) != IdKind::Invalid)
        .filter_map(|id| {
            let program = registered_or_bundled(&registry, id).ok()?;
            let reply: serde_json::Value = query(&program, "current-session", cwd).ok()?;
            (reply["version"] == crate::contract::CONTRACT_VERSION && reply["id"] == id)
                .then(|| (id.to_owned(), reply))
        })
        .collect()
}

/// Read one host's persisted session metadata through its adapter.
pub fn sessions(cwd: &Path, id: &str) -> Result<serde_json::Value, String> {
    session_records(cwd, id, false)
}

pub(crate) fn session_index(cwd: &Path, id: &str) -> Result<serde_json::Value, String> {
    session_records(cwd, id, true)
}

fn session_records(cwd: &Path, id: &str, index_only: bool) -> Result<serde_json::Value, String> {
    let program = selected_cached(cwd, id)?;
    let reply = if index_only {
        process::session_index(&program, cwd, None)?
    } else {
        process::query(&program, "sessions", cwd)?
    };
    validate_sessions(id, reply)
}

pub(crate) fn session_activity(
    cwd: &Path,
    id: &str,
    program: &Path,
    request: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let reply = validate_sessions(id, process::session_index(program, cwd, Some(request))?)?;
    if reply["session_activity"] != true {
        return Err(format!(
            "{id} 适配程序未返回会话活动，请与 aigit-agent 一起升级"
        ));
    }
    Ok(reply)
}

fn validate_sessions(id: &str, reply: serde_json::Value) -> Result<serde_json::Value, String> {
    if reply["version"] != crate::contract::CONTRACT_VERSION
        || reply["id"].as_str() != Some(id)
        || !reply["sessions"].is_array()
    {
        return Err(format!("{id} 宿主会话历史响应格式无效"));
    }
    Ok(reply)
}
