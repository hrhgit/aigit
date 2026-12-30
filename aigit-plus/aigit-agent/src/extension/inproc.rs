//! In-process fast-path for bundled Rust host adapters (`claude`, `codex`, `agy`, `dsh`).
//!
//! Keeps the exact same admission, registration, session-binding, and write-receipt
//! semantics as `host hook` v1 wire, while avoiding the second process spawn and
//! JSON pipe round-trip whenever the adapter runs without an overriding `AIGIT_AGENT_BIN`.

use super::hook::{same_program_path, validate_event_fields};
use super::{process, selected_cached};
use crate::contract::{
    CONTRACT_VERSION, HookEvent, Host, HostBinding, HostHookResolvers, Moment, Reply,
};
use crate::core;
use aigit_host_kit::adapter::HookError;
use aigit_plugin_kit::platform;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn should_run_inproc(program: &Path) -> bool {
    let Some(raw) = std::env::var_os("AIGIT_AGENT_BIN") else {
        return true;
    };
    let env_bin = PathBuf::from(raw);
    if !env_bin.is_absolute() {
        return false;
    }
    let Some(sibling) = program
        .parent()
        .and_then(|dir| platform::find_in_dir(dir, "aigit-agent"))
    else {
        return false;
    };
    same_program_path(&sibling, &env_bin)
}

/// Execute a bundled host hook directly in-process when `AIGIT_AGENT_BIN` is
/// unset or resolves to the sibling `aigit-agent` binary. Returns `Ok(None)` to
/// fall back to the v1 wire pipe against an overriding `AIGIT_AGENT_BIN`.
pub fn run_bundled_hook(host: &dyn Host, event: &HookEvent) -> Result<Option<i32>, HookError> {
    let program = platform::invoked_exe().map_err(|e| e.to_string())?;
    if !should_run_inproc(&program) {
        return Ok(None);
    }
    process::check_nested("hook")?;
    let id = host.name();
    let cwd = match &event.cwd {
        Some(path) => {
            if !path.is_absolute() {
                return Err("事件的 cwd 必须与调用目录相同".into());
            }
            if !path.is_dir() {
                return Err(
                    format!("启动 aigit-agent 失败：工作目录不存在 {}", path.display()).into(),
                );
            }
            path.clone()
        }
        None => std::env::current_dir().map_err(|e| e.to_string())?,
    };
    let mut facts = host.normalize(event);
    facts.event.host = id.into();
    facts.event.cwd = Some(cwd.clone());
    validate_event_fields(&facts.event)?;
    // A preview alone cannot start a session. With no directory state there
    // are no notes to deliver and no need to query the host registry, unless a
    // write hook extension (e.g. `aigit-card`) is registered for planned writes.
    if event.moment == Moment::BeforeTool
        && !facts.foreground_hold
        && event
            .tool
            .as_ref()
            .is_some_and(|tool| tool.background == Some(false) && tool.whole_file_writes.is_empty())
        && core::place::Place::locate(&cwd).is_none_or(|place| {
            !core::state::state_path(&place.data(), &place.root.to_string_lossy()).exists()
                && core::config::Config::load_for(&place).on_write.is_empty()
        })
    {
        let out = host.render_hook(Some(event), None, &Reply::Nothing);
        io::stdout()
            .write_all(out.stdout.as_bytes())
            .and_then(|()| io::stdout().flush())
            .map_err(|err| err.to_string())?;
        if !out.stderr.is_empty() {
            eprint!("{}", out.stderr);
        }
        return Ok(Some(out.code));
    }
    let repository = aigit_host_kit::hook_repository(&cwd, &facts.event).unwrap_or(cwd);
    let expected = selected_cached(&repository, id)?;
    if !same_program_path(&expected, &program) {
        return Err(format!("{id} 的调用程序与登记的绝对路径不一致，请检查安装").into());
    }
    let binding = HostBinding {
        version: CONTRACT_VERSION,
        wake: host.wake_capabilities(),
    };
    let resolvers = HostHookResolvers::bound(host, event, binding);
    let (reply, receipt) = core::delivery::receipt::decide_bound(&facts, &resolvers)?;
    if !facts.replies.allows(&reply)
        || (receipt.is_some() && matches!(reply.non_empty(), Reply::Nothing))
    {
        drop(receipt);
        return Err("本次调用无法交付 aigit-agent 回复".into());
    }
    let (rendered, carries_reply) = host.render_for_delivery(event, &reply);
    let written = {
        let mut out = io::stdout().lock();
        out.write_all(rendered.stdout.as_bytes())
            .and_then(|()| out.flush())
    };
    if let Some(receipt) = receipt {
        if written.is_ok() && carries_reply {
            receipt.confirm()?;
        } else {
            drop(receipt);
        }
    }
    written.map_err(HookError::native_output)?;
    if !rendered.stderr.is_empty() {
        eprint!("{}", rendered.stderr);
    }
    Ok(Some(rendered.code))
}
