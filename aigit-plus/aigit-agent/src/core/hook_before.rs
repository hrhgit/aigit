//! `BeforeTool` hold pre-acquisition and cross-directory visitor write helpers
//! extracted from `hook.rs` to keep each module focused and concise.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold::{self, BgSource};
use super::hook::{Call, seen};
use super::place::Place;
use super::record;
use super::run::now;
use super::state::{self, DirState};
use super::where_dir::{Target, main_checkout_warning, resolve_target};
use super::word::agent_of;
use crate::contract::{HookEvent, Host, Reply, Tool};
use std::path::PathBuf;

/// Pre-acquire kernel `aigit hold` before a declared background tool or
/// foreground shell/multi-file tool starts executing (uses `lock_light` per M-24,
/// logs lock errors per L-08, respects `late_after_end` per S-02, and routes
/// cross-dir patches to the target worktree without mutating its state per S-04).
pub(super) fn before_tool_hold(host: &dyn Host, event: &HookEvent, tool: &Tool) {
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let target = resolve_target(event, cwd.clone());
    let (owner_place, visitor_target) = match target {
        Some(Target::Local(place)) => (Some(place), None),
        Some(Target::Visitor(target_place)) if !tool.background => {
            let cwd_place = cwd.as_deref().and_then(Place::locate);
            (cwd_place, Some(target_place))
        }
        Some(Target::Visitor(_)) => (cwd.as_deref().and_then(Place::locate), None),
        Some(Target::OutsideMainWrite(_)) | None => return,
    };

    let agent = agent_of(event);
    let at = now();
    let Some(place) = owner_place else {
        // Cross-dir foreground patch from outside any aigit worktree: hold the
        // target directly without creating or touching target DirState (S-04).
        if let Some(target_place) = visitor_target {
            let fg_secs = Config::load_for(&target_place).foreground_hold;
            if fg_secs > 0 {
                let key = hold::tool_key(&agent, tool.id.as_deref());
                if let Err(e) =
                    aigit_plugin_kit::aigit::hold(&target_place.root, &key, Some(fg_secs))
                {
                    eprintln!("aigit-agent: 没能占住目录、挡住主干并入：{}", e.message);
                }
            }
        }
        return;
    };

    let config = Config::load_for(&place);
    if !tool.background && config.foreground_hold == 0 {
        return;
    }
    let dir = place.root.to_string_lossy().into_owned();
    let mut locked = match state::lock_light(&place.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return;
        }
    };
    hold::expire_stale(&mut locked.state, at);
    let late_after_end = match seen(&mut locked, &place, host, event, at) {
        Ok(late) => late,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return;
        }
    };
    if !late_after_end {
        if tool.background {
            hold::acquire_background(
                &mut locked.state,
                &place,
                &agent,
                BgSource::Provisional {
                    tool_id: tool.id.clone(),
                    task_id: host.tool_task_id(event),
                },
                at,
                config.background_hold,
            );
        } else {
            hold::acquire_foreground(
                &mut locked.state,
                &place,
                visitor_target.as_ref().map(|p| p.root.as_path()),
                &agent,
                tool.id.as_deref(),
                visitor_target.is_none() && host.may_promote_foreground_to_async(tool),
                host.tool_task_id(event),
                at,
                config.foreground_hold,
            );
        }
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
}

/// Release any foreground hold recorded in `cwd`'s state (or directly on `target`)
/// before `AfterTool` enters the `Target::Visitor` branch (S-04).
pub(super) fn release_visitor_origin_hold(
    host: &dyn Host,
    event: &HookEvent,
    cwd: &Option<PathBuf>,
    target: &Place,
) {
    let Some(tool) = event.tool.as_ref() else {
        return;
    };
    if !host.needs_foreground_hold(tool) {
        return;
    }
    let agent = agent_of(event);
    let at = now();
    if let Some(cwd_place) = cwd.as_deref().and_then(Place::locate) {
        let dir = cwd_place.root.to_string_lossy().into_owned();
        if let Ok(mut locked) = state::lock_light(&cwd_place.data(), &dir) {
            hold::release_foreground_for_visitor(
                &mut locked.state,
                &cwd_place,
                &agent,
                tool.id.as_deref(),
                at,
            );
            if let Err(e) = locked.save(false) {
                eprintln!("aigit-agent: {e}");
            }
        }
    } else {
        hold::release_direct_foreground(&target.root, &agent, tool.id.as_deref());
    }
}

/// Cross-directory visitor write (S-01): record the written file(s) as a
/// version in the target worktree and report active words directly hung on
/// those files, without modifying target session state, `readlog`, or `hold`.
pub(super) fn visitor_after_tool(call: &Call, state: &mut DirState) -> Reply {
    let Some(tool) = call.event.tool.as_ref() else {
        return Reply::Nothing;
    };
    let step = record::after_tool(state, &call.place, &call.aigit, tool);
    if let Some(look) = &step.look {
        refresh(state, &call.place, &call.aigit, look);
        conflict::peers(state, &call.aigit, look, &step.files);
        record::observe(state, look, record::head_of(&call.place, look));
    }
    let wait_cache = std::cell::OnceCell::new();
    let mut reply = deliver::say_visitor(state, call.host, call.event, &step.files, || {
        *wait_cache.get_or_init(|| Config::load_for(&call.place).wait)
    });
    if let Some(warn) = main_checkout_warning(call, tool) {
        reply = deliver::attach_note_only(call.host, call.event, reply, warn);
    }
    reply
}
