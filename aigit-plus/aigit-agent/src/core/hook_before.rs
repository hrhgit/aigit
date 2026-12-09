//! `BeforeTool` hold pre-acquisition, verification-start version snapshots,
//! and unified cross-directory visitor hold/write handling.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold::{self, BgSource};
use super::hook::{Call, handle_late_after_end, is_late_after_end, record_agent_head, seen};
use super::note::agent_of;
use super::record;
use super::run::now;
use super::state::{self, DirState};
use super::where_dir::{self, Target};
use crate::contract::{HookEvent, Host, Reply, Tool};

/// Deterministic agent id under which a cross-directory visitor's holds are
/// stored in the target directory's `DirState`.
pub(super) fn visitor_agent(event: &HookEvent) -> String {
    let raw = agent_of(event);
    if !raw.is_empty() {
        format!("visitor:{raw}")
    } else if let Some(s) = event
        .session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        format!("visitor:{s}")
    } else {
        "visitor".to_string()
    }
}

/// Pre-acquire kernel `aigit hold` before a background, async-capable, or
/// foreground shell/multi-file tool starts executing, and snapshot the current
/// version for local foreground shell commands.
///
/// Both local and cross-directory visitor holds (including from outside-repo
/// cwd and background visitor tools) are stored in the target directory's
/// `DirState` via the exact same hold functions.
pub(super) fn before_tool_hold(host: &dyn Host, event: &HookEvent, tool: &Tool) {
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(resolved) = where_dir::resolve(event, cwd) else {
        return;
    };
    let (place, visitor) = match resolved.target {
        Target::Local(place) => (place, false),
        Target::Visitor(target_place) => (target_place, true),
        Target::OutsideMainWrite => return,
    };

    let at = now();
    let dir = place.root.to_string_lossy().into_owned();
    let mut locked = match state::lock_light(&place.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return;
        }
    };
    hold::expire_stale(&mut locked.state, at);
    let agent = if visitor {
        visitor_agent(event)
    } else {
        if is_late_after_end(&locked.state, event) {
            handle_late_after_end(&mut locked, &place, event, at);
            return;
        }
        if let Err(e) = seen(&mut locked, &place, host, event, at) {
            eprintln!("aigit-agent: {e}");
            return;
        }
        let local_agent = agent_of(event);
        if let Some(head) = place.head_fast() {
            record_agent_head(&mut locked.state, &local_agent, Some(&head));
            let key = hold::tool_key(&local_agent, tool.id.as_deref());
            locked.state.landing.record_tool_head(key, head);
        }
        local_agent
    };

    let config = Config::load_for(&place);
    if tool.background == Some(true) {
        let call_seq = if visitor {
            at
        } else {
            locked.state.session.hook_seq
        };
        hold::acquire_background(
            &mut locked.state,
            &place,
            &agent,
            BgSource::Pending {
                tool_id: tool.id.clone(),
                task_id: tool.task_id.clone(),
                call_seq,
            },
            at,
            config.background_hold,
        );
    } else {
        let may_promote_async = !visitor && tool.background.is_none();
        hold::acquire_foreground(
            &mut locked.state,
            &place,
            &agent,
            tool.id.as_deref(),
            may_promote_async,
            tool.task_id.clone(),
            at,
            config.foreground_hold,
        );
        if !visitor
            && config.foreground_hold > 0
            && tool.command.is_some()
            && let Some(ver) = locked.state.repo.version.clone()
        {
            let key = hold::tool_key(&agent, tool.id.as_deref());
            locked.state.landing.record_check_start(key, ver);
        }
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
}

/// Cross-directory visitor `AfterTool`: update/release visitor holds in the
/// target directory's `DirState` via the same `hold::on_after_tool` path as
/// local calls, record the written file(s) as a version in the target workdir,
/// and report active notes directly hung on those files without modifying the
/// target's session identity or `looklog`.
pub(super) fn visitor_after_tool(call: &Call, state: &mut DirState, at: u64) -> Reply {
    let Some(tool) = call.event.tool.as_ref() else {
        return Reply::Nothing;
    };
    let v_agent = visitor_agent(call.event);
    hold::on_after_tool(state, &call.place, call.host, tool, &v_agent, at, at);
    let step = record::after_tool(state, &call.place, &call.aigit, tool);
    if let Some(snap) = &step.snapshot {
        refresh(state, &call.place, &call.aigit, snap);
        conflict::peers(state, &call.aigit, snap, &step.files);
        record::observe(state, snap, record::head_of(&call.place, snap));
    }
    deliver::say_visitor(state, call.host, call.event, &step.files, || {
        Config::load_for(&call.place).wait
    })
}
