//! What the core does at each moment a host calls.

use super::config::Config;
use super::conflict;
use super::deliver::{self, refresh};
use super::hold;
use super::look::Look;
use super::place::{self, Place, is_new_place};
use super::premise::Wait;
use super::readlog;
use super::record::{self, Step};
use super::run::{Aigit, git, now};
use super::state::{self, DirState};
use super::timing::{self, Landing};
use super::turn;
use super::word::{CORE, Word, agent_of};
use super::words;
use crate::contract::{HookEvent, Host, Moment, Reply, Tool};
use std::path::PathBuf;

/// One hook call in one work directory.
pub struct Call<'a> {
    pub host: &'a dyn Host,
    pub event: &'a HookEvent,
    pub place: Place,
    pub aigit: Aigit,
}

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    // Nothing is said or refused before a tool runs: what is to be said goes
    // into its result. Not even the state is read.
    if event.moment == Moment::BeforeTool {
        return Reply::Nothing;
    }
    let cwd = event.cwd.clone().or_else(|| std::env::current_dir().ok());
    let Some(place) = where_called(event, cwd) else {
        return Reply::Nothing;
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
    seen(&mut locked.state, host, event);
    call.aigit.set_agent(agent_env(host, event, &locked.state));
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
    hold::ensure(&call.place.data(), &locked.state);
    reply
}

/// The work directory a call is about: the one holding the files it names
/// (a subagent may write in another directory by absolute path); the
/// session's directory for calls that name none (shell commands), or
/// whose files are in no directory of a repository using aigit.
fn where_called(event: &HookEvent, cwd: Option<PathBuf>) -> Option<Place> {
    let named = event.tool.iter().flat_map(|t| {
        let writes = t.writes.iter().flatten();
        writes.chain(&t.reads).chain(&t.looks)
    });
    let mut tried = Vec::new();
    for path in named.take(MAX_LOCATED) {
        let abs = match (&cwd, path.is_absolute()) {
            (_, true) => path.clone(),
            (Some(cwd), false) => cwd.join(path),
            (None, false) => continue,
        };
        let Some(dir) = abs.ancestors().find(|d| d.is_dir()) else {
            continue;
        };
        if tried.iter().any(|t: &PathBuf| t == dir) {
            continue;
        }
        tried.push(dir.to_path_buf());
        if let Some(mut place) = Place::locate(dir) {
            // Do not hijack a session's worktree onto the main checkout when an
            // agent writes outside its own `cwd` into `aigit.main`: stay on the
            // session's directory so `after_tool` can warn without polluting
            // main checkout state.
            if let Some(cwd_dir) = &cwd
                && !place::is_within(cwd_dir, &place.root)
                && place
                    .main_checkout()
                    .is_some_and(|(main_root, _)| place::is_within(&place.root, &main_root))
            {
                continue;
            }
            // Relative paths stay relative to where the session is.
            place.cwd = cwd.clone().unwrap_or_else(|| dir.to_path_buf());
            return Some(place);
        }
    }
    cwd.and_then(|cwd| Place::locate(&cwd))
}

/// The most paths of one call looked at to find its work directory: a
/// search may name many, and all of them are mostly in one directory.
const MAX_LOCATED: usize = 8;

/// Value for `AIGIT_AGENT` (`<host>/<session>`) when recording versions:
/// host name plus the session id already known for this directory.
fn agent_env(host: &dyn Host, event: &HookEvent, state: &DirState) -> Option<String> {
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
    let session = state.session.as_deref().or(event.session.as_deref())?;
    let session = session.trim();
    if session.is_empty() || session.contains(['\n', '\r', '\0']) {
        return None;
    }
    Some(format!("{vendor}/{session}"))
}

/// Note which session works here, whether it has ended, and who is above
/// a subagent. Only the main agent's session counts as the session.
fn seen(state: &mut DirState, host: &dyn Host, event: &HookEvent) {
    state.last_hook = now();
    state.host = Some(event.host.clone());
    state.idle = None;
    state.learn(event);
    if event.subagent.is_some() {
        return;
    }
    if event.moment == Moment::SessionEnd {
        if event.session.is_none() || event.session == state.session {
            state.session_ended = Some(now());
            state.background = None;
            state.close_session();
        }
        return;
    }
    if event.session.is_some() && event.session != state.session {
        let had_session = state.session.is_some();
        state.session = event.session.clone();
        state.new_session(had_session);
        state.wake_to = None;
    }
    if let Some(to) = host.wake_address(event) {
        state.wake_to = Some(to);
    }
    state.session_ended = None;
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
    state.last_files.clear();
    let session = call.event.session.clone().unwrap_or_default();
    if state.reminded.as_deref() == Some(session.as_str()) {
        return Reply::Nothing;
    }
    let reply = Reply::Context {
        text: words::SESSION_START.into(),
    };
    if !call.host.can_reply(call.event, &reply) {
        return Reply::Nothing;
    }
    state.reminded = Some(session);
    reply
}

/// Start of a turn, or before a model call: nothing new is said; only words
/// left due at a moment the host could not carry them. The start of a turn
/// also looks at the directory (a commit made between turns is not the
/// agent's).
fn due(call: &Call, state: &mut DirState) -> Reply {
    if call.event.moment == Moment::TurnStart {
        look_now(call, state);
    }
    let (agent, wait) = (agent_of(call.event), confirm_wait(call, state));
    deliver::say(state, call.host, call.event, &agent, &[], wait)
}

/// How long words wait for their teller (`aigit-agent.confirmWait`,
/// `aigit-agent.checkWait`). The configuration is read only when some word
/// not said yet may wait (see `premise.rs`): most calls have none.
pub fn confirm_wait(call: &Call, state: &DirState) -> Wait {
    if state.words.iter().any(|w| state.awaits(w)) {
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
    if tool.background {
        state.background.get_or_insert(now());
    }
    // Read only when a rule needs it: most steps need none, and reading
    // starts a git.
    let config = std::cell::OnceCell::new();
    let config = || config.get_or_init(|| Config::load(&call.place.root));
    // A call that failed read nothing.
    let reads: Vec<String> = tool
        .reads
        .iter()
        .filter(|_| tool.ok != Some(false))
        .filter_map(|p| call.place.relative(p))
        .collect();
    note_looks(call, state, tool);
    let step = record::after_tool(state, &call.place, &call.aigit, tool);
    state.wrote(&agent, &step.files);
    let head = step
        .look
        .as_ref()
        .and_then(|look| record::head_of(&call.place, look));
    let mut look = step.look.clone();
    // A tool that only reads asks aigit when events marked the directory, or
    // when HEAD moved since a file it is reading was previously seen (so
    // re-reading a changed file still notifies even without `on-event`).
    let fast_head = if head.is_some() {
        None
    } else {
        call.place.head_fast()
    };
    let cur_head = head.as_deref().or(fast_head.as_deref());
    let reread_after_move = look.is_none()
        && cur_head.is_some_and(|h| {
            reads
                .iter()
                .any(|p| state.seen.get(p).is_some_and(|old| old != h))
        });
    if look.is_none() && (state.stirred.is_some() || reread_after_move) {
        look = call.aigit.status().ok().map(|v| Look::from(&v));
    }
    if let Some(look) = &look {
        refresh(state, &call.place, &call.aigit, look);
        conflict::peers(state, &call.aigit, look, &step.files);
        record::switch(state, look);
    }
    // Signal 4: written into a new place. Land the version from before.
    let new_place = step.writes.iter().any(|w| is_new_place(&state.batch, w));
    let mut blocked = false;
    if new_place
        && let (Some(before), Some(look)) = (step.before.as_deref(), look.as_ref())
        && !state.batch.is_empty()
    {
        blocked = land(call, state, look, before, "new_place", None) == Landing::Blocked;
    }
    count_step(state, &step);
    let (signal, commit_subject) =
        landing_signal(call, state, tool, &step, head.as_deref(), blocked, config);
    if let Some(signal) = signal {
        if look.is_none() {
            look = call.aigit.status().ok().map(|v| Look::from(&v));
            if let Some(fresh) = &look {
                refresh(state, &call.place, &call.aigit, fresh);
                record::switch(state, fresh);
            }
        }
        if let Some(look) = look.as_ref().filter(|l| l.version.is_some()) {
            land_with_subject(call, state, look, signal, commit_subject.as_deref());
        }
    }
    if let Some(look) = &look {
        record::observe(
            state,
            look,
            head.or_else(|| record::head_of(&call.place, look)),
        );
    }
    let wait = confirm_wait(call, state);
    let mut reply = deliver::say_read(
        state,
        call.host,
        call.event,
        &agent,
        &step.files,
        &reads,
        wait,
    );
    if let Some(warn) = main_checkout_warning(call, tool) {
        reply = attach_main_checkout_warning(call, state, &agent, reply, warn);
    }
    record_seen(
        call,
        state,
        look.as_ref(),
        fast_head.as_deref(),
        &reads,
        &step.files,
    );
    state.last_files = step.files;
    reply
}

const MAIN_CHECKOUT_WARN_KEY: &str = "main-checkout-write";

/// When a tool wrote to target(s) outside `event.cwd` that land inside the
/// repository's `aigit.main` checkout, return a warning message. Zero extra
/// git commands when all write targets stay inside `event.cwd`.
fn main_checkout_warning(call: &Call, tool: &Tool) -> Option<String> {
    let cwd = call.event.cwd.as_deref()?;
    let writes = tool.writes.as_deref()?;
    let outside: Vec<PathBuf> = writes
        .iter()
        .map(|p| call.place.absolute(p))
        .filter(|abs| !place::is_within(abs, cwd))
        .collect();
    if outside.is_empty() {
        return None;
    }
    let (main_root, branch) = call.place.main_checkout()?;
    if place::is_within(cwd, &main_root) {
        return None;
    }
    let mut hit: Vec<String> = outside
        .iter()
        .filter_map(|abs| place::relative_to(&main_root, abs))
        .collect();
    if hit.is_empty() {
        return None;
    }
    hit.sort();
    hit.dedup();
    Some(words::wrote_main_checkout(
        &main_root.to_string_lossy(),
        &branch,
        &hit,
    ))
}

fn attach_main_checkout_warning(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    reply: Reply,
    warn: String,
) -> Reply {
    let formatted = format!("（aigit 附注）{warn}");
    let can_carry = call.host.can_reply(
        call.event,
        &Reply::Context {
            text: String::new(),
        },
    );
    if can_carry {
        return match reply {
            Reply::Nothing => Reply::Context { text: formatted },
            Reply::Context { mut text } => {
                text.push('\n');
                text.push_str(&formatted);
                Reply::Context { text }
            }
            other => other,
        };
    }
    // Hosts that cannot reply on AfterTool (e.g. agy) carry it on the next
    // BeforeModel / TurnStart via a one-shot due note.
    let mut word = Word::new(
        CORE,
        MAIN_CHECKOUT_WARN_KEY,
        false,
        vec![MAIN_CHECKOUT_WARN_KEY.into()],
        warn,
    );
    word.owner = Some(agent.to_string());
    word.due.push(MAIN_CHECKOUT_WARN_KEY.into());
    state.put(word, false);
    reply
}

/// Signals 2, 3, 5 land the version of this moment; only from a version
/// this step recorded. One landing moment per step at most is counted.
fn landing_signal<'a>(
    call: &Call,
    state: &DirState,
    tool: &Tool,
    step: &Step,
    head: Option<&str>,
    blocked: bool,
    config: impl Fn() -> &'a Config,
) -> (Option<&'static str>, Option<String>) {
    let recorded = step.look.as_ref().filter(|_| !blocked);
    let checked = |look: &Look| is_checked(tool, look, || &config().checks);
    let commit_subject =
        recorded.and_then(|l| record::committed_subject(state, &call.place, l, head));
    let signal = if commit_subject.is_some() {
        Some("commit")
    } else if recorded.is_some_and(checked) {
        Some("check")
    } else if !blocked
        && !state.batch.is_empty()
        // `idleSteps` is at least 1: no step idle yet needs no settings.
        && state.idle_steps > 0
        && state.idle_steps >= config().idle_steps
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
        .or(state.head.as_deref())
        .map(str::to_string)
        .or_else(|| record::head(&call.place));
    if let Some(h) = seen_head.as_deref() {
        state.note_seen(h, reads);
        state.note_seen(h, files);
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

/// Count a step toward signal 5, and add what it wrote to the batch.
fn count_step(state: &mut DirState, step: &Step) {
    if step.touched || !step.files.is_empty() {
        state.idle_steps = 0;
    } else {
        state.idle_steps += 1;
    }
    for file in &step.files {
        if !state.batch.contains(file) {
            state.batch.push(file.clone());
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
        state.idle_steps = 0;
    }
    landing
}

/// Ask to land `version` for `signal`; what was batched is then on its way.
/// A landing asked for by a commit says the commit's subject; any other
/// says the work directory's name, and aigit adds the files it changes on
/// main when it lands (`files` of the request, see `timing::land`).
fn land(
    call: &Call,
    state: &mut DirState,
    look: &Look,
    version: &str,
    signal: &str,
    subject: Option<&str>,
) -> Landing {
    let (place, aigit) = (&call.place, &call.aigit);
    let message = if signal == "commit" {
        match subject {
            Some(s) => s.to_string(),
            None => git(&place.root, &["log", "-1", "--format=%s"]).unwrap_or_default(),
        }
    } else {
        let name = place.root.file_name().unwrap_or_default().to_string_lossy();
        name.to_string()
    };
    let landing = timing::land(state, place, aigit, look, version, signal, &message);
    if matches!(landing, Landing::Asked(_)) {
        state.batch.clear();
    }
    landing
}

/// Whether `tool` is a foreground verification command that succeeded without
/// changing files. `checks` is read only when the command itself is checked.
fn is_checked<'a>(tool: &Tool, look: &Look, checks: impl FnOnce() -> &'a [String]) -> bool {
    !tool.background
        && tool.ok == Some(true)
        && look.published.is_none()
        && tool
            .command
            .as_deref()
            .is_some_and(|c| timing::is_check(c, checks()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_tool_never_triggers_signal_3_even_when_ok() {
        let look = Look::default();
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
        assert!(!is_checked(&tool, &look, || &[]));
        tool.background = false;
        assert!(is_checked(&tool, &look, || &[]));
    }
}
