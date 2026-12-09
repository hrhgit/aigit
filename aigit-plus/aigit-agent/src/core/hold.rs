//! Keeping main out of a busy work directory via kernel `aigit hold`:
//!
//! - **Background work** (`BG_KEY = "aigit-agent"`): acquired when a
//!   background command or subagent is launched (`BeforeTool` provisional,
//!   `AfterTool` / `TurnEnd(background: true)` confirmed) with TTL
//!   `aigit-agent.backgroundHold` (default 7200s); released when the turn
//!   settles, the session switches/ends, or the TTL expires in the kernel.
//! - **Foreground shell / multi-file tools** (`aigit-agent-tool` or
//!   `aigit-agent-tool-<hash>`): acquired at `BeforeTool` with TTL
//!   `aigit-agent.foregroundHold` (default 600s, `0` disables) so automatic
//!   catch-up merges never disrupt a running build/test or multi-file patch;
//!   released at `AfterTool` (after any background promotion acquires `BG_KEY`
//!   so there is zero unheld gap) and drained on `BeforeModel`/`TurnStart`/
//!   `TurnEnd`/`SessionEnd` if a tool was permission-denied before `AfterTool`.
//!
//! All `aigit hold` subprocesses are collected into a [`HoldPlan`] while the
//! directory state lock is held and executed after `locked.save()` + `drop`.

use super::place::Place;
use super::run::now;
use super::state::{Background, DirState, ToolHold};

/// Kernel hold key for background work (`aigit hold --key aigit-agent`).
pub const BG_KEY: &str = "aigit-agent";
const TOOL_KEY_PREFIX: &str = "aigit-agent-tool";

/// Kernel hold operations to execute after releasing the directory state lock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoldPlan {
    /// `(key, Some(secs))` = acquire/refresh; `(key, None)` = release.
    ops: Vec<(String, Option<u64>)>,
}

impl HoldPlan {
    pub fn acquire(&mut self, key: impl Into<String>, secs: u64) {
        if secs == 0 {
            return;
        }
        let key = key.into();
        self.ops.retain(|(k, _)| k != &key);
        self.ops.push((key, Some(secs)));
    }

    pub fn release(&mut self, key: impl Into<String>) {
        let key = key.into();
        // If this plan already re-acquires the same key, do not cancel it.
        if self.ops.iter().any(|(k, s)| k == &key && s.is_some()) {
            return;
        }
        if !self.ops.iter().any(|(k, _)| k == &key) {
            self.ops.push((key, None));
        }
    }

    /// Execute planned `aigit hold` calls outside the directory lock.
    /// Acquires run before releases so foreground->background auto-promotion
    /// never leaves an unheld gap.
    pub fn apply(&self, place: &Place) {
        for (key, secs) in self.ops.iter().filter(|(_, s)| s.is_some()) {
            if let Err(e) = aigit_plugin_kit::aigit::hold(&place.root, key, *secs) {
                eprintln!("aigit-agent: 没能占住目录、挡住主干并入：{}", e.message);
            }
        }
        for (key, _) in self.ops.iter().filter(|(_, s)| s.is_none()) {
            if let Err(e) = aigit_plugin_kit::aigit::hold(&place.root, key, None) {
                eprintln!("aigit-agent: 没能放开目录占用 {key}：{}", e.message);
            }
        }
    }
}

/// Deterministic kernel-valid hold key for a foreground tool call.
pub fn tool_key(tool_id: Option<&str>) -> String {
    let Some(id) = tool_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return TOOL_KEY_PREFIX.to_string();
    };
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{TOOL_KEY_PREFIX}-{hash:016x}")
}

/// Whether confirmed background work is currently active and its kernel hold
/// has not yet expired.
pub fn background_active(state: &DirState) -> bool {
    let at = now();
    state
        .session
        .background
        .as_ref()
        .is_some_and(|bg| !bg.provisional && bg_still_held(bg, at))
}

fn bg_still_held(bg: &Background, at: u64) -> bool {
    // Legacy state files written before `until` existed have `until == 0`;
    // treat them as still potentially held so `--release` cleans them up.
    bg.until == 0 || bg.until > at
}

/// Drop an already-expired background lease from `state` without spawning a
/// subprocess (the kernel automatically cleans up expired holds).
pub fn expire_stale_bg(state: &mut DirState, at: u64) {
    if state
        .session
        .background
        .as_ref()
        .is_some_and(|bg| bg.until > 0 && bg.until <= at)
    {
        state.session.background = None;
    }
}

/// Acquire or refresh the background hold (provisional at `BeforeTool`,
/// confirmed at `AfterTool` / `TurnEnd`).
pub fn acquire_bg(
    state: &mut DirState,
    plan: &mut HoldPlan,
    at: u64,
    secs: u64,
    provisional: bool,
    tool_id: Option<String>,
) {
    if secs == 0 {
        return;
    }
    let until = at.saturating_add(secs);
    if provisional {
        state
            .session
            .mark_background_provisional(at, until, tool_id);
    } else {
        state.session.mark_background_confirmed(at, until);
    }
    plan.acquire(BG_KEY, secs);
}

/// Clear `state.session.background` and plan releasing `BG_KEY` if unexpired.
pub fn release_bg(state: &mut DirState, plan: &mut HoldPlan, at: u64) {
    if let Some(bg) = state.session.background.take()
        && bg_still_held(&bg, at)
    {
        plan.release(BG_KEY);
    }
}

/// Clear a speculative `BeforeTool` background lease and plan releasing
/// `BG_KEY` if unexpired.
pub fn release_provisional_bg(state: &mut DirState, plan: &mut HoldPlan, at: u64) {
    if let Some(bg) = state.session.take_provisional_background()
        && bg_still_held(&bg, at)
    {
        plan.release(BG_KEY);
    }
}

/// Acquire a foreground tool hold at `BeforeTool`.
pub fn acquire_tool(
    state: &mut DirState,
    plan: &mut HoldPlan,
    agent: &str,
    tool_id: Option<&str>,
    at: u64,
    secs: u64,
) {
    if secs == 0 {
        return;
    }
    state.session.tool_holds.retain(|h| h.until > at);
    let key = tool_key(tool_id);
    let until = at.saturating_add(secs);
    state.session.tool_holds.retain(|h| h.key != key);
    state.session.tool_holds.push(ToolHold {
        key: key.clone(),
        agent: agent.to_string(),
        until,
    });
    plan.acquire(key, secs);
}

/// Release a foreground tool hold matching `tool_id` at `AfterTool`.
pub fn release_tool(state: &mut DirState, plan: &mut HoldPlan, tool_id: Option<&str>, at: u64) {
    if state.session.tool_holds.is_empty() {
        return;
    }
    let key = tool_key(tool_id);
    let mut active = false;
    state.session.tool_holds.retain(|h| {
        if h.key == key {
            if h.until > at {
                active = true;
            }
            false
        } else {
            h.until > at
        }
    });
    if active {
        plan.release(key);
    }
}

/// Drain and plan releasing all foreground tool holds owned by `agent`
/// (recovers holds left behind when `BeforeTool` is denied or aborted).
pub fn drain_agent_tool_holds(state: &mut DirState, plan: &mut HoldPlan, agent: &str, at: u64) {
    if state.session.tool_holds.is_empty() {
        return;
    }
    let mut kept = Vec::new();
    for h in std::mem::take(&mut state.session.tool_holds) {
        if h.agent == agent {
            if h.until > at {
                plan.release(h.key);
            }
        } else if h.until > at {
            kept.push(h);
        }
    }
    state.session.tool_holds = kept;
}

/// Drain and plan releasing all active background and foreground tool holds
/// (used on `SessionEnd`, `switch_session`, and settled `TurnEnd`).
pub fn drain_all_holds(state: &mut DirState, plan: &mut HoldPlan, at: u64) {
    release_bg(state, plan, at);
    for h in std::mem::take(&mut state.session.tool_holds) {
        if h.until > at {
            plan.release(h.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_key_is_kernel_plain_and_distinct_per_id() {
        assert_eq!(tool_key(None), "aigit-agent-tool");
        assert_eq!(tool_key(Some("  ")), "aigit-agent-tool");
        let k1 = tool_key(Some("call/1: weird!"));
        let k2 = tool_key(Some("call/2: weird!"));
        assert_ne!(k1, k2);
        assert!(k1.starts_with("aigit-agent-tool-"));
        assert!(
            k1.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        );
    }

    #[test]
    fn plan_deduplicates_and_keeps_acquire_over_release() {
        let mut plan = HoldPlan::default();
        plan.acquire(BG_KEY, 600);
        plan.release(BG_KEY);
        assert_eq!(plan.ops, vec![(BG_KEY.to_string(), Some(600))]);
    }
}
