//! What the core does at each moment a host calls.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold;
use super::look::Look;
use super::outcome::{LAND_ENV, LAND_FAILED};
use super::place::{self, Place, is_new_place};
use super::premise::Wait;
use super::readlog;
use super::record::{self, Step};
use super::run::{Aigit, git, now};
use super::state::{self, DirState};
use super::timing::{self, Landing};
use super::turn;
use super::where_dir::{Target, main_checkout_warning, resolve_target};
use super::word::{CORE, agent_of};
use super::words;
use crate::contract::{HookEvent, Host, Moment, Reply, Tool};

/// One hook call in one work directory.
pub struct Call<'a> {
    pub host: &'a dyn Host,
    pub event: &'a HookEvent,
    pub place: Place,
    pub aigit: Aigit,
}

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    // Nothing is said or refused before a tool runs: what is to be said goes
    // into its result. Only when the host explicitly declares a background
    // tool up front (e.g. Claude Bash `run_in_background: true`, Monitor, agy
    // `IsDaemon: true`) do we pre-acquire `hold` so catch-up merges stay out
    // between `PreToolUse` and `PostToolUse`.
    if event.moment == Moment::BeforeTool {
        if event.tool.as_ref().is_some_and(|t| t.background) {
            before_tool_background(host, event);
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
    seen(&mut locked.state, host, event);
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
        Moment::TurnStart | Moment::BeforeModel => due(&call, &mut locked.state),
        Moment::AfterTool => after_tool(&call, &mut locked.state),
        Moment::TurnEnd => return turn::turn_end(&call, locked),
    };
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    let needs_hold = locked.state.session.background.is_some();
    drop(locked);
    hold::ensure(&call.place, needs_hold);
    reply
}

/// Pre-acquire the directory's `hold` lock before a declared background tool
/// starts executing, closing the catch-up merge race between `PreToolUse` and
/// `PostToolUse`.
fn before_tool_background(host: &dyn Host, event: &HookEvent) {
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(place) = cwd.and_then(|c| Place::locate(&c)) else {
        return;
    };
    let dir = place.root.to_string_lossy().into_owned();
    let Ok(mut locked) = state::lock(&place.data(), &dir) else {
        return;
    };
    seen(&mut locked.state, host, event);
    let tool_id = event.tool.as_ref().and_then(|t| t.id.clone());
    locked
        .state
        .session
        .mark_background_provisional(now(), tool_id);
    if let Err(e) = locked.save(false) {
        eprintln!("aigit-agent: {e}");
    }
    drop(locked);
    hold::ensure(&place, true);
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
        *wait_cache.get_or_init(|| Config::load(&call.place.root).wait)
    });
    if let Some(warn) = main_checkout_warning(call, tool) {
        reply = deliver::attach_note_only(call.host, call.event, reply, warn);
    }
    reply
}

/// Note which session works here, whether it has ended, and who is above
/// a subagent. Only the main agent's session counts as the session.
fn seen(state: &mut DirState, host: &dyn Host, event: &HookEvent) {
    state.session.hook_seq = state.session.hook_seq.saturating_add(1);
    state.session.last_hook = now();
    state.session.host = Some(event.host.clone());
    state.session.idle = None;
    state.session.idle_unsure = false;
    state.learn(event);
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
            state.close_session();
        }
        return;
    }
    if let Some(new_id) = &event.session
        && state.session.id.as_deref() != Some(new_id.as_str())
    {
        state.switch_session(new_id.clone());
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
fn due(call: &Call, state: &mut DirState) -> Reply {
    let agent = agent_of(call.event);
    if call.event.subagent.is_none() {
        state.session.clear_provisional_background();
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
        *wait_cache.get_or_init(|| Config::load(&call.place.root).wait)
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
        Config::load(&call.place.root).wait
    } else {
        Wait::default()
    }
}

/// After a tool: record the version, look for a landing moment, say the
/// words hung on the files it changed.
fn after_tool(call: &Call, state: &mut DirState) -> Reply {
    let Some(tool) = call.event.tool.as_ref() else {
        return Reply::Nothing;
    };
    let agent = agent_of(call.event);
    if tool.background && tool.ok != Some(false) {
        state.session.mark_background_confirmed(now());
    } else {
        state.session.clear_provisional_background();
    }
    // Read only when a rule needs it: most steps need none, and reading
    // starts a git.
    let config = std::cell::OnceCell::new();
    let config = || config.get_or_init(|| Config::load(&call.place.root));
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

/// Evaluate mid-turn landing signals (4: new_place, 2: commit, 5: idle) and
/// record verified versions for Signal 3 (`check`, which lands at `TurnEnd`
/// rather than racing `cargo fmt` / `git commit` mid-turn, #97/#103).
#[allow(clippy::too_many_arguments)]
fn maybe_land_after_tool<'a>(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    tool: &Tool,
    step: &Step,
    head: Option<&str>,
    look: &mut Option<Look>,
    config: impl Fn() -> &'a Config,
) {
    let bg_active = hold::background_active(&call.place.data(), state);
    // Signal 4: written into a new place. Paused while background work is
    // active (S-09), while still inside the same model step (S-08), or when a
    // single multi-file tool also edits the current batch (all non-test writes
    // must land in a new place, S-08).
    let same_model_step = state.landing.same_model_step(agent);
    let mut non_test_writes = step
        .writes
        .iter()
        .filter(|w| place::kind(w) != place::Kind::Test)
        .peekable();
    let all_new_place = non_test_writes.peek().is_some()
        && non_test_writes.all(|w| is_new_place(&state.landing.batch, w));
    let new_place = !bg_active && !same_model_step && all_new_place;
    let mut blocked = false;
    if new_place
        && let (Some(before), Some(cur_look)) = (step.before.as_deref(), look.as_ref())
        && !state.landing.batch.is_empty()
    {
        blocked = land(call, state, cur_look, before, "new_place", None) == Landing::Blocked;
    }
    count_step(state, agent, step);
    // Track Signal 3 verification without landing mid-turn (#97/#103):
    // concurrent Edit + check inside the same `BeforeModel` batch is not
    // trusted to have tested the newly written version (M-18).
    let concurrent_write = state.landing.has_before_model && state.landing.same_model_step(agent);
    if let Some(cur_look) = step.look.as_ref().filter(|_| !blocked) {
        if !concurrent_write && is_checked(tool, step, cur_look, || &config().checks) {
            state.landing.checked_version = cur_look.version.clone();
        } else if step.touched || !step.files.is_empty() {
            state.landing.checked_version = None;
        }
    }
    let (signal, commit_subject) =
        landing_signal(call, state, tool, step, head, blocked, bg_active, config);
    if let Some(signal) = signal {
        if signal == "idle" {
            state.landing.idle_steps = 0;
        }
        if look.is_none() {
            *look = call.aigit.status().ok().map(|v| Look::from(&v));
            if let Some(fresh) = look.as_ref() {
                refresh(state, &call.place, &call.aigit, fresh);
                record::switch(state, fresh);
            }
        }
        if let Some(cur_look) = look.as_ref() {
            if cur_look.version.is_some() {
                land_with_subject(call, state, cur_look, signal, commit_subject.as_deref());
            } else if signal == "idle" {
                state.landing.clear_batch();
            }
        }
    }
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
    let fast_head = if head.is_some() {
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

/// Signals 2 (`commit`) and 5 (`idle`) land the version of this moment mid-turn.
/// Signal 3 (`check`) records `checked_version` and lands at `TurnEnd` (#97/#103).
#[allow(clippy::too_many_arguments)]
fn landing_signal<'a>(
    call: &Call,
    state: &DirState,
    tool: &Tool,
    step: &Step,
    head: Option<&str>,
    blocked: bool,
    bg_active: bool,
    config: impl Fn() -> &'a Config,
) -> (Option<&'static str>, Option<String>) {
    let recorded = step.look.as_ref().filter(|_| !blocked);
    let commit_subject = recorded.and_then(|l| {
        record::committed_subject(state, &call.place, l, head, tool.writes.is_none())
    });
    let signal = if commit_subject.is_some() {
        Some("commit")
    } else if !blocked
        && !bg_active
        && !state.landing.batch.is_empty()
        // `idleSteps` is at least 1: no step idle yet needs no settings.
        && state.landing.idle_steps > 0
        && state.landing.idle_steps >= config().idle_steps
    {
        Some("idle")
    } else {
        None
    };
    (signal, commit_subject)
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

/// Count a step toward signal 5, and add what it wrote to the batch (unless
/// `publish` just confirmed there is no open change to land).
fn count_step(state: &mut DirState, agent: &str, step: &Step) {
    if step.touched || !step.files.is_empty() {
        state.landing.idle_steps = 0;
    } else {
        state.landing.idle_steps += 1;
    }
    if step.look.as_ref().is_some_and(|l| l.change.is_none()) {
        state.landing.clear_batch();
        return;
    }
    for file in &step.files {
        if !state.landing.batch.contains(file) {
            state.landing.batch.push(file.clone());
        }
        if place::kind(file) != place::Kind::Test {
            state.landing.record_batch_step(agent);
        }
    }
}

/// Ask to land the version of this moment.
pub fn land_now(call: &Call, state: &mut DirState, look: &Look, signal: &str) -> Landing {
    land_with_subject(call, state, look, signal, None)
}

fn land_with_subject(
    call: &Call,
    state: &mut DirState,
    look: &Look,
    signal: &str,
    subject: Option<&str>,
) -> Landing {
    let Some(version) = look.version.clone() else {
        return Landing::Nothing;
    };
    let landing = land(call, state, look, &version, signal, subject);
    if landing != Landing::Nothing {
        state.landing.idle_steps = 0;
    }
    landing
}

/// Ask to land `version` for `signal`; what was batched is then on its way.
/// Unified landing message (#97): uses the commit subject when asked by a
/// commit, else reuses the newest unlanded local commit subject on the branch
/// (skipping aigit catch-up merges) if one exists, else falls back to the work
/// directory's name with aigit's changed-file summary (`files: 3`).
fn land(
    call: &Call,
    state: &mut DirState,
    look: &Look,
    version: &str,
    signal: &str,
    subject: Option<&str>,
) -> Landing {
    let (place, aigit) = (&call.place, &call.aigit);
    let (message, use_files_summary) = if signal == "commit" {
        let msg = match subject {
            Some(s) => s.to_string(),
            None => git(&place.root, &["log", "-1", "--format=%s"]).unwrap_or_default(),
        };
        (msg, false)
    } else if let Some(branch_msg) = record::unlanded_branch_subject(state, place, look) {
        (branch_msg, false)
    } else {
        let name = place.root.file_name().unwrap_or_default().to_string_lossy();
        (name.to_string(), true)
    };
    let landing = timing::land(
        state,
        place,
        aigit,
        look,
        version,
        signal,
        &message,
        use_files_summary,
    );
    if matches!(landing, Landing::Asked(_)) {
        state.landing.clear_batch();
        if state.landing.checked_version.as_deref() == Some(version) {
            state.landing.checked_version = None;
        }
    }
    landing
}

/// Whether `tool` is a foreground verification command that succeeded without
/// changing user files (allowing base-only `catch_up` versions, M-06).
/// Extra `checks` config is read lazily only when built-in `CHECKS` do not match (M-21).
fn is_checked<'a>(
    tool: &Tool,
    step: &Step,
    look: &Look,
    checks: impl FnOnce() -> &'a [String],
) -> bool {
    !tool.background
        && tool.ok == Some(true)
        && look.version.is_some()
        && (look.published.is_none() || step.catch_up_only)
        && tool
            .command
            .as_deref()
            .is_some_and(|c| timing::is_check_lazy(c, checks))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_tool_never_triggers_signal_3_even_when_ok() {
        let look = Look {
            version: Some("v1".into()),
            ..Look::default()
        };
        let step = Step::default();
        let mut tool = Tool {
            name: "Bash".into(),
            id: None,
            writes: None,
            reads: vec![],
            looks: vec![],
            command: Some("cargo test".into()),
            ok: Some(true),
            background: true,
        };
        assert!(!is_checked(&tool, &step, &look, || &[]));
        tool.background = false;
        assert!(is_checked(&tool, &step, &look, || &[]));
    }
}
