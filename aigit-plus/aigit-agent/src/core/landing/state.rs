//! Plugin-local landing tracking state (`LandingTrack`): batch & idle-step
//! counters for Signals 4/5, model-step separation for parallel multi-file
//! writes, verification-start snapshots, exact unconfirmed requests, and
//! turn-end env-fault report cursor.
//!
//! All fields and raw mutators are `pub(super)` so only `core/landing/` can
//! modify landing state.

use super::inherited::Failure;
use super::outcome;
use super::report;
use super::request::{Pending, RequestError};
use crate::core::delivery::note::CORE;
use crate::core::state::DirState;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Key of the once-only plain note hung when a failed check blocks auto-landing.
pub(super) const CHECK_FAILED_NOTE: &str = "check-failed";

/// Maximum in-flight foreground shell tool snapshots tracked in `check_starts`.
const MAX_CHECK_STARTS: usize = 64;

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// Plugin-local landing state (no kernel queue/outcome/reverted mirrors;
/// outcomes and reverted status are read directly from CLI `LandingView`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(in crate::core) struct LandingTrack {
    /// The exact enqueue whose receipt is still unknown, across hook processes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pending: Option<Pending>,
    /// An explicit command refusal without a queue row to show in status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) request_error: Option<RequestError>,
    /// Files written since landing was last asked for (Signals 4 and 5).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) batch: Vec<String>,
    /// Monotonic counter incremented on each main-agent `BeforeModel` (and on
    /// `TurnStart` once `has_before_model` is observed so turns never share a step).
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub(super) model_step: u64,
    /// Per-subagent model-step counters (isolated from main agent).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) subagent_steps: BTreeMap<String, u64>,
    /// `model_step` (for `batch_agent`) when `batch` last received a non-test write.
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub(super) batch_step: u64,
    /// Agent that made the last non-test write into `batch` (`""` = main agent).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) batch_agent: String,
    /// Whether this session has seen any `BeforeModel` boundary.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) has_before_model: bool,
    /// Steps in a row that touched none of `batch` (Signal 5).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub(super) idle_steps: u32,
    /// Version that passed a foreground verification command whose version was
    /// unchanged from `BeforeTool` to `AfterTool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) checked_version: Option<String>,
    /// Check scopes (e.g. `"cargo test"`, `"pytest"`) that failed and
    /// have not passed since. Persists across sessions (`reset_session` keeps
    /// it) until each failure passes an active rerun, a
    /// newer landing succeeds, or the change closes.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) check_failed: BTreeSet<String>,
    /// Only scopes whose entire outstanding failure has comparable evidence.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) review: BTreeMap<String, Failure>,
    /// Check scopes released after background review proved another directory's
    /// main failure blocked them without a passing isolated retry (`scope -> main_commit`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) unverified: BTreeMap<String, String>,
    /// Version whose landing attempt was skipped solely because of `check_failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) skipped_version: Option<String>,
    /// `last_landed.version` observed when `check_failed` was marked (`None` if
    /// nothing had landed yet in this change), so a later successful landing
    /// clears `check_failed` even if the change stays open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) check_failed_landed: Option<String>,
    /// Snapshot of `repo.version` captured when a foreground shell tool entered
    /// `BeforeTool`, keyed by `hold::tool_key(agent, tool_id)`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) check_starts: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) review_starts: BTreeMap<String, report::Start>,
    /// Last local test run seen before the call. Overlapping runs in one
    /// directory have no unambiguous result and therefore cannot clear checks.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) local_starts: BTreeMap<String, Option<String>>,
    /// Snapshot of `HEAD` captured when a tool entered `BeforeTool`, keyed by
    /// `hold::tool_key(agent, tool_id)`, so backgrounded commands whose `AfterTool`
    /// arrives after an intervening `BeforeModel` still detect commits they made.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) tool_heads: BTreeMap<String, String>,
    /// Newest `HEAD` already handled as a commit boundary in this session, so a
    /// concurrent tool that started earlier never re-triggers the same commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) last_commit_head: Option<String>,
    /// Queue entry id of the latest environment fault already reported on stderr
    /// at a boundary (so each env-fault entry prints once).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reported_env_entry: Option<i64>,
}

impl LandingTrack {
    /// Whether any check kind is currently recorded as failed.
    pub(super) fn has_failed_checks(&self) -> bool {
        !self.check_failed.is_empty()
    }

    /// Whether any check scope was released as unverified on the current change.
    pub(super) fn has_unverified(&self) -> bool {
        !self.unverified.is_empty()
    }

    /// Record that check kind `kind` failed while `last_landed` was the newest
    /// landed version of the current change.
    pub(super) fn mark_check_failed(
        &mut self,
        kind: &str,
        last_landed: Option<&str>,
        failure: Option<&Failure>,
    ) {
        self.unverified.remove(kind);
        if self.check_failed.insert(kind.to_owned()) {
            if let Some(failure) = failure {
                self.review.insert(kind.to_owned(), failure.clone());
            }
        } else if !self
            .review
            .get(kind)
            .zip(failure)
            .is_some_and(|(a, b)| a.same_check(b))
        {
            // A different or unobserved error in the same scope still needs a rerun.
            self.review.remove(kind);
        }
        self.check_failed_landed = last_landed.map(str::to_string);
    }

    /// Clear check kind `kind` after a passing run. Returns whether all failed
    /// checks are now cleared.
    pub(super) fn clear_check_kind(&mut self, kind: &str) -> bool {
        self.check_failed
            .retain(|failed| !crate::core::check_cmd::covers(kind, failed));
        self.review
            .retain(|scope, _| self.check_failed.contains(scope));
        self.unverified
            .retain(|scope, _| !crate::core::check_cmd::covers(kind, scope));
        if self.check_failed.is_empty() {
            self.skipped_version = None;
            if self.unverified.is_empty() {
                self.check_failed_landed = None;
            }
            true
        } else {
            false
        }
    }

    /// Clear all failed checks, unverified scopes, skipped version, and baseline.
    pub(super) fn clear_check_failed(&mut self) {
        self.check_failed.clear();
        self.review.clear();
        self.unverified.clear();
        self.check_failed_landed = None;
        self.skipped_version = None;
    }

    /// Clear `checked_version` when it matches `version`.
    pub(super) fn clear_checked_if(&mut self, version: Option<&str>) {
        if version.is_some() && self.checked_version.as_deref() == version {
            self.checked_version = None;
        }
    }

    /// Current model step counter for `agent` (`""` = main agent).
    pub(super) fn step_of(&self, agent: &str) -> u64 {
        if agent.is_empty() {
            self.model_step
        } else {
            self.subagent_steps.get(agent).copied().unwrap_or(0)
        }
    }

    /// Increment the model step counter for `agent` on `BeforeModel` (and on
    /// `TurnStart` only when this host emits `BeforeModel`, so hosts without
    /// `BeforeModel` keep `model_step == 0` and never suppress Signal 4 across
    /// an entire turn).
    pub(super) fn bump_step(&mut self, agent: &str, is_before_model: bool) {
        if is_before_model {
            self.has_before_model = true;
        } else if !self.has_before_model {
            return;
        }
        if agent.is_empty() {
            self.model_step = self.model_step.saturating_add(1);
        } else {
            let entry = self.subagent_steps.entry(agent.to_string()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    /// Whether `agent` is still inside the same `BeforeModel` step that last
    /// wrote a non-test file into `batch`.
    pub(super) fn same_model_step(&self, agent: &str) -> bool {
        let cur = self.step_of(agent);
        cur > 0 && cur == self.batch_step && self.batch_agent == agent
    }

    /// Record that `agent` made a non-test write into `batch` at its current step.
    pub(super) fn record_batch_step(&mut self, agent: &str) {
        self.batch_step = self.step_of(agent);
        self.batch_agent.clear();
        self.batch_agent.push_str(agent);
    }

    /// Clear batched files and step metadata after enqueueing or settling.
    pub(super) fn clear_batch(&mut self) {
        self.batch.clear();
        self.batch_step = 0;
        self.batch_agent.clear();
    }

    /// Reset session-scoped tracking on session switch / end.
    pub(super) fn reset_session(&mut self) {
        self.subagent_steps.clear();
        self.has_before_model = false;
        self.model_step = 0;
        self.batch_step = 0;
        self.batch_agent.clear();
        self.check_starts.clear();
        self.review_starts.clear();
        self.local_starts.clear();
        self.tool_heads.clear();
        self.last_commit_head = None;
    }

    /// Record `version` as the starting snapshot for foreground tool `key`.
    pub(super) fn record_check_start(&mut self, key: String, version: String) {
        insert_bounded(&mut self.check_starts, key, version);
    }

    pub(super) fn record_review_start(&mut self, key: String, mut start: report::Start) {
        if start.report_since.is_some() && !self.review_starts.is_empty() {
            // Overlapping report writers cannot prove which one wrote a file.
            for other in self.review_starts.values_mut() {
                other.report_since = None;
            }
            start.report_since = None;
        }
        insert_bounded(&mut self.review_starts, key, start);
    }

    pub(super) fn take_check_start(&mut self, key: &str) -> Option<String> {
        self.check_starts.remove(key)
    }

    /// Record `head` observed when tool `key` entered `BeforeTool`.
    pub(super) fn record_tool_head(&mut self, key: String, head: String) {
        insert_bounded(&mut self.tool_heads, key, head);
    }

    /// Take and remove the starting `HEAD` recorded for tool `key`.
    pub(super) fn take_tool_head(&mut self, key: &str) -> Option<String> {
        self.tool_heads.remove(key)
    }
}

/// Clear one failed check kind, withdrawing the once-only notice once no
/// failed checks remain.
pub(super) fn clear_check_kind(dir: &mut DirState, kind: &str) {
    let notes: Vec<_> = dir
        .landing
        .review
        .keys()
        .chain(dir.landing.unverified.keys())
        .filter(|scope| crate::core::check_cmd::covers(kind, scope))
        .map(|scope| super::inherited::review_key(scope))
        .collect();
    for key in notes {
        dir.withdraw(CORE, &key);
    }
    if dir.landing.clear_check_kind(kind) {
        dir.withdraw(CORE, CHECK_FAILED_NOTE);
    }
}

/// Release one failed check scope after background review proves it came from
/// another directory's main failure. Never grants `checked_version` credit and
/// never clears sibling scopes.
pub(super) fn release_check_scope(
    dir: &mut DirState,
    scope: &str,
    unverified_commit: Option<String>,
) {
    dir.withdraw(CORE, &super::inherited::review_key(scope));
    dir.landing.check_failed.remove(scope);
    dir.landing.review.remove(scope);
    match unverified_commit {
        Some(commit) => {
            dir.landing.unverified.insert(scope.to_owned(), commit);
        }
        None => {
            dir.landing.unverified.remove(scope);
        }
    }
    if dir.landing.check_failed.is_empty() {
        dir.withdraw(CORE, CHECK_FAILED_NOTE);
        if dir.landing.unverified.is_empty() {
            dir.landing.check_failed_landed = None;
        }
    }
}

/// Clear the failed-check gate and withdraw its once-only notice.
pub(super) fn clear_check_failed(dir: &mut DirState) {
    let notes: Vec<_> = dir
        .landing
        .review
        .keys()
        .map(|scope| super::inherited::review_key(scope))
        .collect();
    for key in notes {
        dir.withdraw(CORE, &key);
    }
    dir.landing.clear_check_failed();
    dir.withdraw(CORE, CHECK_FAILED_NOTE);
}

/// Clear active landing progress, failed-check state, and landing-failure notes
/// (shared by `same_as_main` and `on_change_closed`).
pub(super) fn clear_progress(dir: &mut DirState) {
    dir.landing.pending = None;
    dir.landing.request_error = None;
    dir.landing.clear_batch();
    dir.landing.idle_steps = 0;
    dir.landing.checked_version = None;
    clear_check_failed(dir);
    outcome::withdraw_landing_notes(dir);
}

fn insert_bounded(map: &mut BTreeMap<String, String>, key: String, val: String) {
    if !map.contains_key(&key)
        && map.len() >= MAX_CHECK_STARTS
        && let Some(first) = map.keys().next().cloned()
    {
        map.remove(&first);
    }
    map.insert(key, val);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::delivery::note::Note;

    #[test]
    fn failed_kinds_clear_individually_and_reject_non_array() {
        assert!(serde_json::from_str::<LandingTrack>(r#"{"check_failed":true}"#).is_err());
        assert!(serde_json::from_str::<LandingTrack>(r#"{"check_failed":123}"#).is_err());

        let mut t = LandingTrack::default();
        t.mark_check_failed("cargo clippy", Some("v0"), None);
        t.mark_check_failed("cargo test", Some("v0"), None);
        assert!(!t.clear_check_kind("cargo clippy"));
        assert_eq!(t.check_failed, BTreeSet::from(["cargo test".to_string()]));
        assert_eq!(t.check_failed_landed.as_deref(), Some("v0"));

        assert!(t.clear_check_kind("cargo test"));
        assert!(!t.has_failed_checks());
        assert!(t.check_failed_landed.is_none());
    }

    #[test]
    fn close_session_resets_all_session_scoped_landing_fields_and_keeps_change_state() {
        let mut st = DirState::fresh("/tmp/demo");
        st.session.id = Some("s1".into());
        st.landing.bump_step("", true);
        st.landing.bump_step("sub-1", true);
        st.landing.record_batch_step("");
        st.landing.record_check_start("main:t1".into(), "v1".into());
        st.landing.record_tool_head("main:t1".into(), "h1".into());
        st.landing.last_commit_head = Some("h1".into());
        st.landing.mark_check_failed("cargo test", Some("v0"), None);
        st.landing
            .unverified
            .insert("cargo check".into(), "m1".into());
        st.landing.skipped_version = Some("v1".into());

        // Positive control: switch_session clears session-scoped landing state and keeps check_failed.
        let mut switched = st.clone();
        switched.switch_session("s2".into());
        let sw_json = serde_json::to_value(&switched).unwrap();
        assert!(sw_json["landing"]["model_step"].is_null());
        assert!(sw_json["landing"]["tool_heads"].is_null());
        assert!(sw_json["landing"]["last_commit_head"].is_null());
        assert_eq!(
            sw_json["landing"]["check_failed"],
            serde_json::json!(["cargo test"])
        );
        assert_eq!(
            sw_json["landing"]["unverified"],
            serde_json::json!({"cargo check": "m1"})
        );
        assert_eq!(sw_json["landing"]["skipped_version"], "v1");

        // close_session must go through the same single session-reset entry point.
        st.close_session();
        let closed_json = serde_json::to_value(&st).unwrap();
        for key in [
            "model_step",
            "subagent_steps",
            "has_before_model",
            "batch_step",
            "batch_agent",
            "check_starts",
            "tool_heads",
            "last_commit_head",
        ] {
            assert!(
                closed_json["landing"][key].is_null(),
                "close_session must reset landing.{key}: {}",
                closed_json["landing"]
            );
        }
        assert_eq!(
            closed_json["landing"]["check_failed"],
            serde_json::json!(["cargo test"]),
            "change-scoped check_failed must survive close_session"
        );
        assert_eq!(
            closed_json["landing"]["unverified"],
            serde_json::json!({"cargo check": "m1"})
        );
        assert_eq!(closed_json["landing"]["skipped_version"], "v1");
    }

    #[test]
    fn close_change_clears_change_scoped_landing_state_and_notes_while_keeping_session_steps() {
        let mut st = DirState::fresh("/tmp/demo");
        st.repo.change = Some("c1".into());
        st.landing.bump_step("", true);
        st.landing.record_tool_head("main:t1".into(), "h1".into());
        st.landing.batch.push("src/lib.rs".into());
        st.landing.idle_steps = 3;
        st.landing.checked_version = Some("v1".into());
        st.landing
            .check_starts
            .insert("main:t1".into(), "v1".into());
        st.landing.mark_check_failed("cargo test", Some("v0"), None);
        st.landing
            .unverified
            .insert("cargo check".into(), "m1".into());
        st.landing.skipped_version = Some("v1".into());
        st.landing.reported_env_entry = Some(9);
        st.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one(""),
                CORE,
                CHECK_FAILED_NOTE,
                false,
                vec!["a.rs".into()],
                "x".into(),
            ),
            false,
        );
        st.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one(""),
                CORE,
                "land-failed:7",
                true,
                vec!["a.rs".into()],
                "y".into(),
            ),
            false,
        );
        st.put(
            Note::new(
                crate::core::delivery::note::RecipientSpec::one(""),
                CORE,
                "queue-alarm:7",
                false,
                vec!["a.rs".into()],
                "z".into(),
            ),
            false,
        );

        st.close_change();
        let v = serde_json::to_value(&st).unwrap();
        for key in [
            "batch",
            "idle_steps",
            "checked_version",
            "check_failed",
            "unverified",
            "skipped_version",
            "check_failed_landed",
            "check_starts",
            "reported_env_entry",
        ] {
            assert!(
                v["landing"][key].is_null(),
                "close_change missed {key}: {v}"
            );
        }
        assert_eq!(v["landing"]["model_step"], 1);
        assert_eq!(v["landing"]["tool_heads"]["main:t1"], "h1");
        assert!(st.note(CORE, CHECK_FAILED_NOTE).is_none());
        assert!(st.note(CORE, "land-failed:7").is_none());
        assert!(st.note(CORE, "queue-alarm:7").is_none());
    }
}
