//! What the core does at each moment a host calls.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold::{self, HoldPlan};
use super::hook_land::maybe_land_after_tool;
use super::look::Look;
use super::outcome::{LAND_ENV, LAND_FAILED};
use super::place::Place;
use super::premise::Wait;
use super::readlog;
use super::record;
use super::run::{Aigit, now};
use super::state::{self, DirState};
use super::turn;
use super::where_dir::{Target, main_checkout_warning, resolve_target};
use super::word::{CORE, agent_of};
use super::words;
use crate::contract::{HookEvent, Host, Moment, Reply, Tool};

pub use super::hook_land::land_now;

/// One hook call in one work directory.
pub struct Call<'a> {
    pub host: &'a dyn Host,
    pub event: &'a HookEvent,
    pub place: Place,
    pub aigit: Aigit,
}

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    // Nothing is said or refused before a tool runs: what is to be said goes
    // into its result. Acquire kernel `aigit hold` before background launches
    // and foreground shell/multi-file tools so catch-up merges stay out while
    // the tool runs.
    if event.moment == Moment::BeforeTool {
        if let Some(tool) = event.tool.as_ref()
            && (tool.background || host.needs_foreground_hold(tool))
        {
            before_tool_hold(host, event, tool);
        }
        return Reply::Nothing;
    }
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let (place, visitor) = match resolve_target(event, cwd) {
        Some(Target::Local(place)) => (place, false),
        Some(Target::Visitor(place)) => (place, true),
        Some(Target::OutsideMainWrite(warn)) => {
            return deliver::attach_note_only(host, event, Reply::Nothing, warn);
        }
        None => return Reply::Nothing,
    };
    let mut call = Call {
        host,
        event,
        aigit: Aigit::new(&place.root),
        place,
    };
    let dir = call.place.root.to_string_lossy().into_owned();
    let mut locked = match state::lock(&call.place.data(), &dir) {
        Ok(locked) => locked,
        Err(e) => {
            eprintln!("aigit-agent: {e}");
            return Reply::Nothing;
        }
    };
    if visitor {
        call.aigit
            .set_agent(agent_env(host, event, event.session.as_deref()));
        let reply = visitor_after_tool(&call, &mut locked.state);
        if let Err(e) = locked.save(false) {
            eprintln!("aigit-agent: {e}");
        }
        return reply;
    }
    let at = now();
    let mut plan = HoldPlan::default();
    hold::expire_stale_bg(&mut locked.state, at);
    seen(&mut locked.state, host, event, &mut plan, at);
    let session_id = locked
        .state
        .session
        .id
        .as_deref()
        .or(event.session.as_deref());
    call.aigit.set_agent(agent_env(host, event, session_id));
    let reply = match event.moment {
        Moment::SessionStart => session_start(&call, &mut locked.state),
        Moment::SessionEnd | Moment::BeforeTool => Reply::Nothing,
        Moment::TurnStart | Moment::BeforeModel => due(&call, &mut locked.state, &mut plan, at),
        Moment::AfterTool => after_tool(&call, &mut locked.state, &mut plan, at),
        Moment::TurnEnd => return turn::turn_end(&call, locked, plan),
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    drop(locked);
    plan.apply(&call.place);
    reply
}

/// Pre-acquire kernel `aigit hold` before a declared background tool or
/// foreground shell/multi-file tool starts executing, preventing background
/// catch-up merges from disrupting the running command or patch.
fn before_tool_hold(host: &dyn Host, event: &HookEvent, tool: &Tool) {
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(place) = cwd.and_then(|c| Place::locate(&c)) else {
        return;
    };
    let config = Config::load_for(&place);
    if !tool.background && config.foreground_hold == 0 {
        return;
    }
    let dir = place.root.to_string_lossy().into_owned();
    let Ok(mut locked) = state::lock(&place.data(), &dir) else {
        return;
    };
    let at = now();
    let mut plan = HoldPlan::default();
    hold::expire_stale_bg(&mut locked.state, at);
    seen(&mut locked.state, host, event, &mut plan, at);
    if tool.background {
        hold::acquire_bg(
            &mut locked.state,
            &mut plan,
            at,
            config.background_hold,
            true,
            tool.id.clone(),
        );
    } else {
        let agent = agent_of(event);
        hold::acquire_tool(
            &mut locked.state,
            &mut plan,
            &agent,
            tool.id.as_deref(),
            at,
            config.foreground_hold,
        );
    }
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    drop(locked);
    plan.apply(&place);
}

/// Value for `AIGIT_AGENT` (`<host>/<session>`) when recording versions.
fn agent_env(host: &dyn Host, event: &HookEvent, session: Option<&str>) -> Option<String> {
    let vendor = if !event.host.is_empty() {
        event.host.as_str()
    } else {
        host.name()
    };
    let plain = vendor.starts_with(|c: char| c.is_ascii_alphanumeric())
        && vendor
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !plain {
        return None;
    }
    let session = session?.trim();
    if session.is_empty() || session.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!("{vendor}/{session}"))
}

/// Cross-directory visitor write (S-01): record the written file(s) as a
/// version in the target worktree and report active words directly hung on
/// those files, without modifying target session state, `readlog`, or `hold`.
fn visitor_after_tool(call: &Call, state: &mut DirState) -> Reply {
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

/// Note which session works here, whether it has ended, and who is above
/// a subagent. Only the main agent's session counts as the session.
fn seen(state: &mut DirState, host: &dyn Host, event: &HookEvent, plan: &mut HoldPlan, at: u64) {
    state.session.hook_seq = state.session.hook_seq.saturating_add(1);
    state.session.last_hook = at;
    state.session.host = Some(event.host.clone());
    state.session.idle = None;
    state.session.idle_unsure = false;
    state.learn(event);
    if let Some(sub) = &event.subagent
        && let Some(id) = &sub.id
        && sub.parent.is_none()
        && !sub.parent_is_root
        && !state.session.agents.contains_key(id)
        && let Some((parent, is_root)) = host.resolve_lineage(event)
    {
        state.learn_parent(id, parent.as_deref(), is_root);
    }
    if event.subagent.is_some() {
        // Multi-turn standalone worktree subagent resuming after an earlier exit:
        // reopen `session.ended` only when no main session owns this directory (S-06).
        if state.session.id.is_none() && !event.is_subagent_end() {
            state.session.ended = None;
            state.clear_alarm("session_ended");
        }
        return;
    }
    if event.moment == Moment::SessionEnd {
        if event.session.is_none() || event.session == state.session.id {
            hold::drain_all_holds(state, plan, at);
            state.close_session();
        }
        return;
    }
    if let Some(new_id) = &event.session
        && state.session.id.as_deref() != Some(new_id.as_str())
    {
        hold::drain_all_holds(state, plan, at);
        state.switch_session(new_id.clone());
    }
    // M-15: a racing late TurnEnd / tool hook for an already-ended same session
    // must not resurrect `session.ended` or clear the `session_ended` alarm.
    // Only a fresh SessionStart / TurnStart / BeforeModel reopens the session.
    if state.session.ended.is_some()
        && matches!(
            event.moment,
            Moment::BeforeTool | Moment::AfterTool | Moment::TurnEnd
        )
    {
        return;
    }
    if let Some(to) = host.wake_address(event) {
        state.session.wake_to = Some(to);
    }
    state.session.ended = None;
    state.clear_alarm("session_ended");
}

/// How the directory is now, and what is to be said brought up to date.
/// This is also the HEAD and version the next step is compared with.
pub fn look_now(call: &Call, state: &mut DirState) -> Option<Look> {
    let look = Look::from(&call.aigit.status().ok()?);
    refresh(state, &call.place, &call.aigit, &look);
    record::observe(state, &look, record::head_of(&call.place, &look));
    Some(look)
}

/// Start of a session: only the reminder to commit (once a session). What
/// is held is said by the usual rules once the agent is at work.
fn session_start(call: &Call, state: &mut DirState) -> Reply {
    if call.event.subagent.is_some() {
        return Reply::Nothing;
    }
    look_now(call, state);
    state.session.last_files.clear();
    let session = call.event.session.clone().unwrap_or_default();
    if state.session.reminded.as_deref() == Some(session.as_str()) {
        return Reply::Nothing;
    }
    let reply = Reply::Context {
        text: words::SESSION_START.into(),
    };
    if !call.host.can_reply(call.event, &reply) {
        return Reply::Nothing;
    }
    state.session.reminded = Some(session);
    reply
}

/// Start of a turn, or before a model call: nothing new is said; only words
/// left due at a moment the host could not carry them. The start of a turn
/// also looks at the directory (a commit made between turns is not the
/// agent's). Both `TurnStart` and `BeforeModel` advance the agent's
/// `model_step` so parallel multi-file edits inside one model step never split
/// prematurely via Signal 4 (S-08).
fn due(call: &Call, state: &mut DirState, plan: &mut HoldPlan, at: u64) -> Reply {
    let agent = agent_of(call.event);
    hold::drain_agent_tool_holds(state, plan, &agent, at);
    if call.event.subagent.is_none() {
        hold::release_provisional_bg(state, plan, at);
    }
    if matches!(call.event.moment, Moment::TurnStart | Moment::BeforeModel) {
        state
            .landing
            .bump_step(&agent, call.event.moment == Moment::BeforeModel);
    }
    if call.event.moment == Moment::TurnStart {
        look_now(call, state);
    } else if call.event.moment == Moment::BeforeModel && has_due_landing_failure(state) {
        // Re-check against the center before emitting a deferred landing
        // failure (e.g. agy `PreInvocation`) so an already-landed newer
        // version clears the stale rejection first (#112).
        look_now(call, state);
    }
    let wait_cache = std::cell::OnceCell::new();
    deliver::say(state, call.host, call.event, &agent, &[], || {
        *wait_cache.get_or_init(|| Config::load_for(&call.place).wait)
    })
}

fn has_due_landing_failure(state: &DirState) -> bool {
    state.inbox.words.iter().any(|w| {
        w.from == CORE && matches!(w.key.as_str(), LAND_FAILED | LAND_ENV) && !w.due.is_empty()
    })
}

/// How long words wait for their teller (`aigit-agent.confirmWait`,
/// `aigit-agent.checkWait`). The configuration is read only when some word
/// not said yet may wait (see `premise.rs`): most calls have none.
pub fn confirm_wait(call: &Call, state: &DirState) -> Wait {
    if state.inbox.words.iter().any(|w| state.awaits(w)) {
        Config::load_for(&call.place).wait
    } else {
        Wait::default()
    }
}

/// After a tool: record the version, look for a landing moment, say the
/// words hung on the files it changed.
fn after_tool(call: &Call, state: &mut DirState, plan: &mut HoldPlan, at: u64) -> Reply {
    let Some(tool) = call.event.tool.as_ref() else {
        return Reply::Nothing;
    };
    let agent = agent_of(call.event);
    // Read only when a rule needs it: most steps need none, and reading
    // starts a git.
    let config = std::cell::OnceCell::new();
    let config = || config.get_or_init(|| Config::load_for(&call.place));
    // Acquire background hold BEFORE releasing any foreground tool hold so
    // foreground->background auto-promotion never leaves an unheld gap.
    if tool.background && tool.ok != Some(false) {
        hold::acquire_bg(state, plan, at, config().background_hold, false, None);
    } else {
        hold::release_provisional_bg(state, plan, at);
    }
    hold::release_tool(state, plan, tool.id.as_deref(), at);
    // Only a reading call confirmed to have succeeded counts as having read
    // the file whole (S-12: e.g. Codex returns `tool.ok == None` on plain-string
    // read errors).
    let reads: Vec<String> = tool
        .reads
        .iter()
        .filter(|_| tool.ok == Some(true))
        .filter_map(|p| call.place.relative(p))
        .collect();
    note_looks(call, state, tool);
    let step = record::after_tool(state, &call.place, &call.aigit, tool);
    state.wrote(&agent, &step.files);
    let head = step
        .look
        .as_ref()
        .and_then(|look| record::head_of(&call.place, look));
    let (mut look, fast_head) =
        resolve_after_tool_look(call, state, &agent, &step, &reads, head.as_deref());
    maybe_land_after_tool(
        call,
        state,
        &agent,
        tool,
        &step,
        head.as_deref(),
        &mut look,
        config,
    );
    if let Some(look) = &look {
        record::observe(
            state,
            look,
            head.or_else(|| record::head_of(&call.place, look)),
        );
    } else if state.repo.head.is_none()
        && let Some(h) = &fast_head
    {
        // Initialize HEAD with zero subprocesses on the first read-only hook (M-17).
        state.repo.head = Some(h.clone());
    }
    let mut reply = deliver::say_read(
        state,
        call.host,
        call.event,
        &agent,
        &step.files,
        &reads,
        || config().wait,
    );
    if let Some(warn) = main_checkout_warning(call, tool) {
        reply = deliver::attach_or_defer_note(state, call.host, call.event, &agent, reply, warn);
    }
    record_seen(
        call,
        state,
        &agent,
        look.as_ref(),
        fast_head.as_deref(),
        &reads,
        &step.files,
    );
    state.set_last_files(&agent, step.files);
    reply
}

/// Fetch `Look` for a read-only tool when events marked the directory or HEAD
/// moved since a read file was last seen, then refresh words and peers.
fn resolve_after_tool_look(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    step: &record::Step,
    reads: &[String],
    head: Option<&str>,
) -> (Option<Look>, Option<String>) {
    let mut look = step.look.clone();
    let fast_head = if head.is_some() || (reads.is_empty() && step.files.is_empty()) {
        None
    } else {
        call.place.head_fast()
    };
    let cur_head = head.or(fast_head.as_deref());
    let reread_after_move = look.is_none()
        && cur_head.is_some_and(|h| {
            state.session.seen.get(agent).is_some_and(|seen| {
                reads
                    .iter()
                    .any(|p| seen.get(p).is_some_and(|old| old != h))
            })
        });
    if look.is_none() && (state.inbox.stirred.is_some() || reread_after_move) {
        look = call.aigit.status().ok().map(|v| Look::from(&v));
    }
    if let Some(look) = &look {
        refresh(state, &call.place, &call.aigit, look);
        conflict::peers(state, &call.aigit, look, &step.files);
        record::switch(state, look);
    }
    (look, fast_head)
}

/// Record what this step read or wrote AFTER `refresh` and `say_read`, so
/// files first read after a catch-up record the new HEAD and never trigger
/// a false "changed since you read it" note later.
fn record_seen(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    look: Option<&Look>,
    fast_head: Option<&str>,
    reads: &[String],
    files: &[String],
) {
    if reads.is_empty() && files.is_empty() {
        return;
    }
    let seen_head = look
        .and_then(|l| l.head.as_deref())
        .or(fast_head)
        .or(state.repo.head.as_deref())
        .map(str::to_string)
        .or_else(|| record::head(&call.place));
    if let Some(h) = seen_head.as_deref() {
        state.note_seen(agent, h, reads);
        state.note_seen(agent, h, files);
    }
}

/// Record what a reading or searching tool looked in, relative to the work
/// directory; paths outside it, and the whole directory, are not recorded.
/// A call that failed read nothing.
fn note_looks(call: &Call, state: &mut DirState, tool: &Tool) {
    if tool.ok == Some(false) {
        return;
    }
    let looks: Vec<String> = tool
        .looks
        .iter()
        .filter_map(|p| call.place.relative(p))
        .collect();
    if let Err(e) = readlog::record(&call.place.data(), state, &looks) {
        eprintln!("aigit-agent: {e}");
    }
}
