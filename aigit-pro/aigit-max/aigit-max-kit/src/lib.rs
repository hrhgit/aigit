//! 黑板与消息插件共用的数据模型和确定性合并规则。
//!
//! 两个插件共用记录类型，但各自保存状态、事实引用和逻辑序号。这样只安装
//! 一个插件时，不会读写另一个插件的数据。

mod directory;
mod message;
#[cfg(test)]
mod samples;

pub use directory::*;
pub use message::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const BOARD_FORMAT: u32 = 1;
pub const MESSAGE_FORMAT: u32 = 1;

/// 一次不可变的黑板更新。父编号组成与 Git 类似的历史图。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardChange {
    pub id: String,
    pub clock: u64,
    pub parents: Vec<String>,
    pub machine: String,
    pub agent: Option<String>,
    pub key: String,
    pub value: Option<String>,
    pub note: String,
    pub at: i64,
}

/// 黑板插件自己的状态文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardState {
    pub format: u32,
    pub clock: u64,
    pub board_history: BTreeMap<String, BoardChange>,
}

impl Default for BoardState {
    fn default() -> Self {
        Self {
            format: BOARD_FORMAT,
            clock: 0,
            board_history: BTreeMap::new(),
        }
    }
}

impl BoardState {
    pub fn validate(&self) -> Result<(), String> {
        if self.format != BOARD_FORMAT {
            return Err(format!("黑板数据格式 {} 不受支持", self.format));
        }
        for (id, change) in &self.board_history {
            if id != &change.id
                || id != &message_id(&change.machine, change.clock)
                || change.machine.is_empty()
                || change.key.is_empty()
                || change.clock == 0
                || change.clock > self.clock
            {
                return Err("黑板历史记录与共享逻辑序号不一致".into());
            }
            for parent in &change.parents {
                let Some(parent_change) = self.board_history.get(parent) else {
                    return Err("黑板历史记录缺少父版本".into());
                };
                if parent_change.clock >= change.clock {
                    return Err("黑板历史记录的先后顺序无效".into());
                }
            }
        }
        Ok(())
    }

    pub fn write_board(
        &mut self,
        machine: &str,
        agent: Option<String>,
        key: String,
        value: Option<String>,
        note: String,
        at: i64,
    ) -> BoardChange {
        let clock = self.tick();
        let change = BoardChange {
            id: message_id(machine, clock),
            clock,
            parents: self.board_heads(),
            machine: machine.into(),
            agent,
            key,
            value,
            note,
            at,
        };
        self.board_history.insert(change.id.clone(), change.clone());
        change
    }

    pub fn merge(&mut self, other: Self) -> Result<(), String> {
        other.validate()?;
        for (id, change) in other.board_history {
            match self.board_history.get(&id) {
                Some(old) if old != &change => return Err("同一黑板版本编号对应不同内容".into()),
                Some(_) => {}
                None => {
                    self.board_history.insert(id, change);
                }
            }
        }
        self.clock = self.clock.max(other.clock);
        self.validate()
    }

    pub fn board_value(&self, key: &str) -> Option<&str> {
        self.latest_board().get(key)?.value.as_deref()
    }

    pub fn visible_board(&self) -> BTreeMap<String, String> {
        self.latest_board()
            .into_iter()
            .filter_map(|(key, change)| {
                change
                    .value
                    .as_ref()
                    .map(|value| (key.to_string(), value.clone()))
            })
            .collect()
    }

    fn latest_board(&self) -> BTreeMap<&str, &BoardChange> {
        let mut latest = BTreeMap::new();
        for change in self.board_history.values() {
            let replace = latest
                .get(change.key.as_str())
                .is_none_or(|old: &&BoardChange| {
                    (change.clock, &change.machine) > (old.clock, &old.machine)
                });
            if replace {
                latest.insert(change.key.as_str(), change);
            }
        }
        latest
    }

    pub fn board_heads(&self) -> Vec<String> {
        let parents: BTreeSet<_> = self
            .board_history
            .values()
            .flat_map(|change| change.parents.iter().map(String::as_str))
            .collect();
        self.board_history
            .keys()
            .filter(|id| !parents.contains(id.as_str()))
            .cloned()
            .collect()
    }

    pub fn board_log(&self, key: Option<&str>) -> Vec<&BoardChange> {
        let mut changes: Vec<_> = self
            .board_history
            .values()
            .filter(|change| key.is_none_or(|key| change.key == key))
            .collect();
        changes
            .sort_by(|left, right| (right.clock, &right.machine).cmp(&(left.clock, &left.machine)));
        changes
    }

    pub fn board_change(&self, id: &str) -> Option<&BoardChange> {
        self.board_history.get(id)
    }

    pub fn board_at(&self, id: &str) -> Result<BTreeMap<String, String>, String> {
        if !self.board_history.contains_key(id) {
            return Err("黑板历史版本不存在".into());
        }
        let mut ancestors = BTreeSet::new();
        let mut pending = vec![id.to_string()];
        while let Some(current) = pending.pop() {
            if !ancestors.insert(current.clone()) {
                continue;
            }
            let Some(change) = self.board_history.get(&current) else {
                return Err("黑板历史记录缺少父版本".into());
            };
            pending.extend(change.parents.iter().cloned());
        }
        let mut snapshot = BTreeMap::new();
        for change in ancestors.iter().filter_map(|id| self.board_history.get(id)) {
            let replace = snapshot
                .get(change.key.as_str())
                .is_none_or(|old: &&BoardChange| {
                    (change.clock, &change.machine) > (old.clock, &old.machine)
                });
            if replace {
                snapshot.insert(change.key.as_str(), change);
            }
        }
        Ok(snapshot
            .into_iter()
            .filter_map(|(key, change)| {
                change
                    .value
                    .as_ref()
                    .map(|value| (key.to_string(), value.clone()))
            })
            .collect())
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }
}

pub fn message_id(machine: &str, clock: u64) -> String {
    format!("{machine}:{clock}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_merge_is_order_independent_and_delete_is_a_tombstone() {
        let mut first = BoardState::default();
        first.write_board(
            "a",
            None,
            "topic".into(),
            Some("first".into()),
            "first write".into(),
            1,
        );
        let mut second = BoardState::default();
        second.write_board(
            "b",
            None,
            "topic".into(),
            Some("second".into()),
            "second write".into(),
            2,
        );
        let mut left = first.clone();
        left.merge(second.clone()).unwrap();
        let mut right = second;
        right.merge(first).unwrap();
        assert_eq!(left.visible_board(), right.visible_board());
        assert_eq!(left.board_value("topic"), Some("second"));
        left.write_board("a", None, "topic".into(), None, "delete topic".into(), 3);
        right.merge(left.clone()).unwrap();
        assert_eq!(right.board_value("topic"), None);
        assert_eq!(right.board_log(Some("topic")).len(), 3);
    }

    #[test]
    fn history_keeps_branches_and_reconstructs_past_snapshots() {
        let mut first = BoardState::default();
        let root = first.write_board(
            "machine-a",
            None,
            "topic".into(),
            Some("draft".into()),
            "start".into(),
            10,
        );
        let mut second = first.clone();
        let changed = first.write_board(
            "machine-a",
            Some("codex/session-a".into()),
            "topic".into(),
            Some("reviewed".into()),
            "review complete".into(),
            11,
        );
        second.write_board(
            "machine-b",
            None,
            "other".into(),
            Some("parallel".into()),
            "parallel work".into(),
            12,
        );
        first.merge(second).unwrap();
        assert_eq!(
            first.board_at(&root.id).unwrap(),
            BTreeMap::from([("topic".into(), "draft".into())])
        );
        assert_eq!(first.board_value("topic"), Some("reviewed"));
        assert_eq!(first.board_history.len(), 3);
        assert_eq!(first.board_change(&changed.id).unwrap().parents, [root.id]);
    }

    #[test]
    fn a_new_change_joins_all_heads_after_branches_merge() {
        let mut first = BoardState::default();
        let mut second = BoardState::default();
        let a = first.write_board("a", None, "a".into(), Some("1".into()), "a".into(), 1);
        let b = second.write_board("b", None, "b".into(), Some("1".into()), "b".into(), 1);
        first.merge(second).unwrap();
        let merge = first.write_board("a", None, "c".into(), Some("1".into()), "join".into(), 2);
        assert_eq!(merge.parents, [a.id, b.id]);
        first.validate().unwrap();
    }

    #[test]
    fn messages_merge_once_and_inbox_filters_by_machine_and_agent() {
        let mut sender = MessageState::default();
        let message = sender.send(
            "machine-a",
            Some("codex/session-a".into()),
            "machine-b".into(),
            Some("claude/session-b".into()),
            None,
            "hello".into(),
        );
        let mut receiver = MessageState::default();
        receiver.merge(sender.clone()).unwrap();
        receiver.merge(sender).unwrap();
        assert!(
            receiver
                .inbox("machine-b", Some("codex/session-b"))
                .is_empty()
        );
        assert_eq!(
            receiver.inbox("machine-b", Some("claude/session-b"))[0],
            &message
        );
        assert!(receiver.inbox("machine-a", None).is_empty());
    }

    #[test]
    fn session_snapshots_merge_by_machine_and_can_target_agent_or_session() {
        let mut first = MessageState::default();
        first.update_sessions("machine-a", 100, |_| {
            vec![AgentSession {
                agent: "codex".into(),
                session: "session-a".into(),
                dir: "/work/a".into(),
                idle_since: Some(10),
                title: None,
            }]
        });
        let mut second = MessageState::default();
        second.update_sessions("machine-a", 101, |_| {
            vec![AgentSession {
                agent: "claude".into(),
                session: "session-b".into(),
                dir: "/work/b".into(),
                idle_since: None,
                title: None,
            }]
        });
        let mut left = first.clone();
        left.merge(second.clone()).unwrap();
        let mut right = second;
        right.merge(first).unwrap();
        assert_eq!(left.directory().sessions, right.directory().sessions);
        assert_eq!(
            left.directory().sessions["machine-a"].sessions[0].session,
            "session-b"
        );

        let mut receiver = MessageState::default();
        receiver.send(
            "sender",
            None,
            "machine-a".into(),
            Some("codex".into()),
            None,
            "hello all codex sessions".into(),
        );
        assert_eq!(
            receiver.inbox("machine-a", Some("codex/session-a")).len(),
            1
        );
        assert_eq!(
            receiver.inbox("machine-a", Some("claude/session-a")).len(),
            0
        );
        assert_eq!(
            receiver.inbox("machine-a", Some("claude/session-b")).len(),
            0
        );
    }

    #[test]
    fn session_only_matches_the_exact_id_even_if_it_is_also_an_agent_name() {
        let mut state = MessageState::default();
        state.send(
            "a",
            None,
            "b".into(),
            None,
            Some("codex".into()),
            "hi".into(),
        );
        assert_eq!(state.inbox("b", Some("claude/codex")).len(), 1);
        assert!(state.inbox("b", Some("codex/other")).is_empty());
    }

    #[test]
    fn message_state_without_session_snapshots_remains_readable() {
        let minimal = r#"{"format":1,"clock":1,"messages":{"m:1":{"id":"m:1","clock":1,"from_machine":"m","to_machine":"n","body":"hi"}}}"#;
        let state: MessageState = serde_json::from_str(minimal).unwrap();
        assert!(state.directory().sessions.is_empty());
        state.validate().unwrap();
        assert_eq!(state.messages["m:1"].to_agent, None);
        assert_eq!(state.messages["m:1"].body, "hi");
    }

    #[test]
    fn optional_fields_survive_and_do_not_change_base_message_identity() {
        let basic: MessageState = serde_json::from_str(
            r#"{"format":1,"clock":1,"messages":{"m:1":{"id":"m:1","clock":1,"from_machine":"m","to_machine":"n","body":"hi"}},"future":{"x":1}}"#,
        )
        .unwrap();
        let extended: MessageState = serde_json::from_str(
            r#"{"format":1,"clock":1,"messages":{"m:1":{"id":"m:1","clock":1,"from_machine":"m","to_machine":"n","body":"hi","trace":{"id":"abc"}}},"future":{"x":2}}"#,
        )
        .unwrap();
        assert!(basic.messages["m:1"].same_message(&extended.messages["m:1"]));
        let mut merged = basic;
        merged.merge(extended).unwrap();
        let encoded = serde_json::to_value(merged).unwrap();
        assert_eq!(encoded["messages"]["m:1"]["trace"]["id"], "abc");
        assert_eq!(encoded["future"]["x"], 2);
        assert_eq!(encoded["messages"]["m:1"]["body"], "hi");
    }

    #[test]
    fn optional_directory_changes_do_not_reject_messages_or_other_machines() {
        let mut state: MessageState = serde_json::from_str(
            r#"{"format":1,"clock":0,"messages":{},"sessions":{"a":{"seen_at":5,"sessions":[],"future":7},"b":{"new_shape":true}},"capabilities":{"a":{"seen_at":5,"agents":{}}},"unrelated":{"kept":true}}"#,
        )
        .unwrap();
        state.validate().unwrap();
        assert!(state.directory().sessions.contains_key("a"));
        assert!(!state.directory().sessions.contains_key("b"));
        state.update_sessions("a", 6, |_| Vec::new());
        let encoded = serde_json::to_value(state).unwrap();
        assert_eq!(encoded["sessions"]["b"]["new_shape"], true);
        assert_eq!(encoded["sessions"]["a"]["future"], 7);
        assert_eq!(encoded["unrelated"]["kept"], true);
    }

    #[test]
    fn board_and_message_states_have_separate_shapes() {
        let board = serde_json::to_value(BoardState::default()).unwrap();
        let messages = serde_json::to_value(MessageState::default()).unwrap();
        assert!(serde_json::from_value::<MessageState>(board).is_err());
        assert!(serde_json::from_value::<BoardState>(messages).is_err());

        let board = BoardState {
            format: 99,
            ..Default::default()
        };
        let messages = MessageState {
            format: 99,
            ..Default::default()
        };
        assert!(board.validate().is_err());
        assert!(messages.validate().is_err());
    }
}
