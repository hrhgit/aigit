//! Plugin-local landing tracking state (`LandingTrack`): batch & idle-step
//! counters for Signals 4/5, model-step separation for parallel multi-file
//! writes, verification-start snapshots, and turn-end env-fault report cursor.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Sentinel entry in `LandingTrack::check_failed` representing a legacy boolean
/// `check_failed: true` from older format-8 state files; any passing check clears it.
/// 过渡兼容：等 `state::FORMAT` 升到 9、不再按当前格式直读 format 8 文件后删除。
pub const LEGACY_UNKNOWN_CHECK: &str = "";

/// Maximum in-flight foreground shell tool snapshots tracked in `check_starts`.
const MAX_CHECK_STARTS: usize = 64;

fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// Plugin-local landing state (no kernel queue/outcome mirrors; outcomes are
/// computed from the kernel's `LandingView` via `outcome::settle`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LandingTrack {
    /// Files written since landing was last asked for (Signals 4 and 5).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub batch: Vec<String>,
    /// Monotonic counter incremented on each main-agent `BeforeModel` (and on
    /// `TurnStart` once `has_before_model` is observed so turns never share a step).
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub model_step: u64,
    /// Per-subagent model-step counters (isolated from main agent).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub subagent_steps: BTreeMap<String, u64>,
    /// `model_step` (for `batch_agent`) when `batch` last received a non-test write.
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub batch_step: u64,
    /// Agent that made the last non-test write into `batch` (`""` = main agent).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub batch_agent: String,
    /// Whether this session has seen any `BeforeModel` boundary.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_before_model: bool,
    /// Steps in a row that touched none of `batch` (Signal 5).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub idle_steps: u32,
    /// Version that passed a foreground verification command whose version was
    /// unchanged from `BeforeTool` to `AfterTool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked_version: Option<String>,
    /// Check command prefixes (e.g. `"cargo test"`, `"pytest"`) that failed and
    /// have not passed since; `""` (`LEGACY_UNKNOWN_CHECK`) represents a legacy
    /// boolean `check_failed: true` cleared by any passing check. Persists across
    /// sessions (`reset_session` keeps it) until every recorded check passes, a
    /// newer landing succeeds, or the change closes.
    #[serde(
        default,
        skip_serializing_if = "BTreeSet::is_empty",
        deserialize_with = "deserialize_check_failed"
    )]
    pub check_failed: BTreeSet<String>,
    /// `last_landed.version` observed when `check_failed` was marked (`None` if
    /// nothing had landed yet in this change), so a later successful landing
    /// clears `check_failed` even if the change stays open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_failed_landed: Option<String>,
    /// Snapshot of `repo.version` captured when a foreground shell tool entered
    /// `BeforeTool`, keyed by `hold::tool_key(agent, tool_id)`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub check_starts: BTreeMap<String, String>,
    /// Snapshot of `HEAD` captured when a tool entered `BeforeTool`, keyed by
    /// `hold::tool_key(agent, tool_id)`, so backgrounded commands whose `AfterTool`
    /// arrives after an intervening `BeforeModel` still detect commits they made.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_heads: BTreeMap<String, String>,
    /// Newest `HEAD` already handled as a commit boundary in this session, so a
    /// concurrent tool that started earlier never re-triggers the same commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_commit_head: Option<String>,
    /// Queue entry id of the latest environment fault already reported on stderr
    /// at a boundary (so each env-fault entry prints once).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_env_entry: Option<i64>,
}

impl LandingTrack {
    /// Whether any check kind is currently recorded as failed.
    pub fn has_failed_checks(&self) -> bool {
        !self.check_failed.is_empty()
    }

    /// Record that check kind `kind` failed while `last_landed` was the newest
    /// landed version of the current change.
    pub fn mark_check_failed(&mut self, kind: &str, last_landed: Option<&str>) {
        self.check_failed.insert(kind.to_string());
        self.check_failed_landed = last_landed.map(str::to_string);
    }

    /// Clear check kind `kind` (plus any legacy unknown failure) after a passing
    /// run. Returns whether all failed checks are now cleared.
    pub fn clear_check_kind(&mut self, kind: &str) -> bool {
        self.check_failed.remove(kind);
        self.check_failed.remove(LEGACY_UNKNOWN_CHECK);
        if self.check_failed.is_empty() {
            self.check_failed_landed = None;
            true
        } else {
            false
        }
    }

    /// Clear all failed checks and the baseline landed version.
    pub fn clear_check_failed(&mut self) {
        self.check_failed.clear();
        self.check_failed_landed = None;
    }

    /// Current model step counter for `agent` (`""` = main agent).
    pub fn step_of(&self, agent: &str) -> u64 {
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
    pub fn bump_step(&mut self, agent: &str, is_before_model: bool) {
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
    pub fn same_model_step(&self, agent: &str) -> bool {
        let cur = self.step_of(agent);
        cur > 0 && cur == self.batch_step && self.batch_agent == agent
    }

    /// Record that `agent` made a non-test write into `batch` at its current step.
    pub fn record_batch_step(&mut self, agent: &str) {
        self.batch_step = self.step_of(agent);
        self.batch_agent.clear();
        self.batch_agent.push_str(agent);
    }

    /// Clear batched files and step metadata after enqueueing or settling.
    pub fn clear_batch(&mut self) {
        self.batch.clear();
        self.batch_step = 0;
        self.batch_agent.clear();
    }

    /// Reset session-scoped model-step tracking on session switch / end.
    pub fn reset_session(&mut self) {
        self.subagent_steps.clear();
        self.has_before_model = false;
        self.model_step = 0;
        self.batch_step = 0;
        self.batch_agent.clear();
        self.check_starts.clear();
        self.tool_heads.clear();
        self.last_commit_head = None;
    }

    /// Record `version` as the starting snapshot for foreground tool `key`.
    pub fn record_check_start(&mut self, key: String, version: String) {
        insert_bounded(&mut self.check_starts, key, version);
    }

    /// Take and remove the starting version snapshot for foreground tool `key`.
    pub fn take_check_start(&mut self, key: &str) -> Option<String> {
        self.check_starts.remove(key)
    }

    /// Record `head` observed when tool `key` entered `BeforeTool`.
    pub fn record_tool_head(&mut self, key: String, head: String) {
        insert_bounded(&mut self.tool_heads, key, head);
    }

    /// Take and remove the starting `HEAD` recorded for tool `key`.
    pub fn take_tool_head(&mut self, key: &str) -> Option<String> {
        self.tool_heads.remove(key)
    }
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

/// 过渡兼容：旧的 format 8 状态文件把 `landing.check_failed` 写成布尔值（`true`/`false`）；
/// `true` 读成含 `LEGACY_UNKNOWN_CHECK` 的集合（任意检查通过即清），`false` 或 `null` 读成空集合。
/// 删除条件：`state::FORMAT` 升到 9、不再按当前格式读取 format 8 状态文件后删除此函数与 `LEGACY_UNKNOWN_CHECK`。
fn deserialize_check_failed<'de, D>(deserializer: D) -> Result<BTreeSet<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Visitor;

    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = BTreeSet<String>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a list of failed check kinds or a legacy boolean")
        }

        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
            let mut set = BTreeSet::new();
            if v {
                set.insert(LEGACY_UNKNOWN_CHECK.to_string());
            }
            Ok(set)
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(BTreeSet::new())
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(BTreeSet::new())
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut set = BTreeSet::new();
            while let Some(item) = seq.next_element::<String>()? {
                set.insert(item);
            }
            Ok(set)
        }
    }

    deserializer.deserialize_any(Visitor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_bool_check_failed_deserializes_and_clears_on_any_kind() {
        let mut t: LandingTrack = serde_json::from_str(r#"{"check_failed":true}"#).unwrap();
        assert!(t.has_failed_checks());
        assert!(t.check_failed.contains(LEGACY_UNKNOWN_CHECK));
        assert!(t.clear_check_kind("cargo clippy"));
        assert!(!t.has_failed_checks());

        let f: LandingTrack = serde_json::from_str(r#"{"check_failed":false}"#).unwrap();
        assert!(!f.has_failed_checks());

        let n: LandingTrack = serde_json::from_str(r#"{"check_failed":null}"#).unwrap();
        assert!(!n.has_failed_checks());

        assert!(serde_json::from_str::<LandingTrack>(r#"{"check_failed":123}"#).is_err());
    }

    #[test]
    fn failed_kinds_clear_individually_and_drop_legacy_unknown() {
        let mut t: LandingTrack = serde_json::from_str(r#"{"check_failed":true}"#).unwrap();
        t.mark_check_failed("cargo test", Some("v0"));
        assert!(!t.clear_check_kind("cargo clippy"));
        assert_eq!(t.check_failed, BTreeSet::from(["cargo test".to_string()]));
        assert_eq!(t.check_failed_landed.as_deref(), Some("v0"));

        assert!(t.clear_check_kind("cargo test"));
        assert!(!t.has_failed_checks());
        assert!(t.check_failed_landed.is_none());
    }
}
