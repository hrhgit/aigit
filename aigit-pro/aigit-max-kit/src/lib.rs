//! 与具体远端无关的共享板和智能体消息模型。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FORMAT: u32 = 2;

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: String,
    pub clock: u64,
    pub from_machine: String,
    pub from_agent: Option<String>,
    pub to_machine: String,
    pub to_agent: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedState {
    pub format: u32,
    pub clock: u64,
    pub board_history: BTreeMap<String, BoardChange>,
    pub messages: BTreeMap<String, Message>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            format: FORMAT,
            clock: 0,
            board_history: BTreeMap::new(),
            messages: BTreeMap::new(),
        }
    }
}

impl SharedState {
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("共享数据格式 {} 不受支持", self.format));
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
        if self
            .board_history
            .keys()
            .any(|id| self.messages.contains_key(id))
        {
            return Err("黑板历史和消息编号重复".into());
        }
        for (id, message) in &self.messages {
            if id != &message.id
                || id != &message_id(&message.from_machine, message.clock)
                || message.clock == 0
                || message.clock > self.clock
                || message.to_machine.is_empty()
            {
                return Err("消息编号与发送方信息不一致".into());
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
        let parents = self.board_heads();
        let change = BoardChange {
            id: message_id(machine, clock),
            clock,
            parents,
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

    pub fn send(
        &mut self,
        from_machine: &str,
        from_agent: Option<String>,
        to_machine: String,
        to_agent: Option<String>,
        body: String,
    ) -> Message {
        let clock = self.tick();
        let message = Message {
            id: message_id(from_machine, clock),
            clock,
            from_machine: from_machine.into(),
            from_agent,
            to_machine,
            to_agent,
            body,
        };
        self.messages.insert(message.id.clone(), message.clone());
        message
    }

    pub fn merge(&mut self, other: Self) -> Result<(), String> {
        other.validate()?;
        let remote_clock = other.clock;
        for (id, change) in other.board_history {
            match self.board_history.get(&id) {
                Some(old) if old != &change => return Err("同一黑板版本编号对应不同内容".into()),
                Some(_) => {}
                None => {
                    self.board_history.insert(id, change);
                }
            }
        }
        for (id, message) in other.messages {
            match self.messages.get(&id) {
                Some(old) if old != &message => return Err("同一消息编号对应不同内容".into()),
                Some(_) => {}
                None => {
                    self.messages.insert(id, message);
                }
            }
        }
        self.clock = self.clock.max(remote_clock);
        self.validate()?;
        Ok(())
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
        let parents: std::collections::BTreeSet<_> = self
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
        let mut ancestors = std::collections::BTreeSet::new();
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

    pub fn inbox(&self, machine: &str, agent: Option<&str>) -> Vec<&Message> {
        self.messages
            .values()
            .filter(|message| {
                message.to_machine == machine
                    && (message.to_agent.is_none()
                        || agent.is_none()
                        || message.to_agent.as_deref() == agent)
            })
            .collect()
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
        let mut first = SharedState::default();
        first.write_board(
            "a",
            None,
            "topic".into(),
            Some("first".into()),
            "first write".into(),
            1,
        );
        let mut second = SharedState::default();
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
        let mut first = SharedState::default();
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
        let mut first = SharedState::default();
        let mut second = SharedState::default();
        let a = first.write_board("a", None, "a".into(), Some("1".into()), "a".into(), 1);
        let b = second.write_board("b", None, "b".into(), Some("1".into()), "b".into(), 1);
        first.merge(second).unwrap();
        let merge = first.write_board("a", None, "c".into(), Some("1".into()), "join".into(), 2);
        assert_eq!(merge.parents, [a.id, b.id]);
        first.validate().unwrap();
    }

    #[test]
    fn messages_merge_once_and_inbox_filters_by_machine_and_agent() {
        let mut sender = SharedState::default();
        let message = sender.send(
            "machine-a",
            Some("codex/session-a".into()),
            "machine-b".into(),
            Some("claude/session-b".into()),
            "hello".into(),
        );
        let mut receiver = SharedState::default();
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
    fn unsupported_formats_are_rejected() {
        let mut state = SharedState::default();
        state.format = 1;
        assert!(state.validate().is_err());
    }
}
