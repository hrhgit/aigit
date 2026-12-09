//! Mid-turn landing signals evaluated after a tool call (Signals 2, 3, 4, 5)
//! and unified landing message resolution (#97).

use super::config::Config;
use super::deliver::refresh;
use super::hold;
use super::hook::Call;
use super::look::Look;
use super::place::{self, is_new_place};
use super::record::{self, Step};
use super::run::{git, now};
use super::state::DirState;
use super::timing::{self, Landing};
use crate::contract::Tool;

/// Evaluate mid-turn landing signals (4: new_place, 2: commit, 5: idle) and
/// record verified versions for Signal 3 (`check`, which lands at `TurnEnd`
/// rather than racing `cargo fmt` / `git commit` mid-turn, #97/#103).
#[allow(clippy::too_many_arguments)]
pub(super) fn maybe_land_after_tool<'a>(
    call: &Call,
    state: &mut DirState,
    agent: &str,
    tool: &Tool,
    step: &Step,
    head: Option<&str>,
    look: &mut Option<Look>,
    config: impl Fn() -> &'a Config,
) {
    let bg_active = hold::any_confirmed_background_active(state, now());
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
    // Signal 2 also obeys "no landing while background work runs" (M-09):
    // both background commands containing `git commit` and foreground commits
    // while another background task runs defer landing; the unlanded branch
    // commit subject is preserved by `unlanded_branch_subject` when landing runs.
    let commit_subject = (!bg_active && !tool.background)
        .then(|| {
            recorded.and_then(|l| {
                record::committed_subject(state, &call.place, l, head, tool.writes.is_none())
            })
        })
        .flatten();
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

/// Count a step toward signal 5, and add what it wrote to the batch (unless
/// `publish` just confirmed there is no open change to land).
fn count_step(state: &mut DirState, agent: &str, step: &Step) {
    if step.touched || !step.files.is_empty() {
        state.landing.idle_steps = 0;
    } else if !state.landing.batch.is_empty() {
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
