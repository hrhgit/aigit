//! 与具体远端无关的共享板和智能体消息模型。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FORMAT: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardEntry {
    pub clock: u64,
    pub machine: String,
    pub value: Option<String>,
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
    pub board: BTreeMap<String, BoardEntry>,
    pub messages: BTreeMap<String, Message>,
}

impl Default for SharedState {
    fn default() -> Self {
        Self {
            format: FORMAT,
            clock: 0,
            board: BTreeMap::new(),
            messages: BTreeMap::new(),
        }
    }
}

impl SharedState {
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("共享数据格式 {} 不受支持", self.format));
        }
        if self
            .board
            .values()
            .any(|entry| entry.machine.is_empty() || entry.clock == 0 || entry.clock > self.clock)
        {
            return Err("黑板条目与共享逻辑序号不一致".into());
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

    pub fn set(&mut self, machine: &str, key: String, value: String) -> u64 {
        let clock = self.tick();
        self.board.insert(
            key,
            BoardEntry {
                clock,
                machine: machine.into(),
                value: Some(value),
            },
        );
        clock
    }

    pub fn delete(&mut self, machine: &str, key: String) -> u64 {
        let clock = self.tick();
        self.board.insert(
            key,
            BoardEntry {
                clock,
                machine: machine.into(),
                value: None,
            },
        );
        clock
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
        for (key, entry) in other.board {
            let replace = self
                .board
                .get(&key)
                .is_none_or(|old| (entry.clock, &entry.machine) > (old.clock, &old.machine));
            if replace {
                self.board.insert(key, entry);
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
        Ok(())
    }

    pub fn board_value(&self, key: &str) -> Option<&str> {
        self.board.get(key)?.value.as_deref()
    }

    pub fn visible_board(&self) -> BTreeMap<String, String> {
        self.board
            .iter()
            .filter_map(|(key, entry)| {
                entry
                    .value
                    .as_ref()
                    .map(|value| (key.clone(), value.clone()))
            })
            .collect()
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
        first.set("a", "topic".into(), "first".into());
        let mut second = SharedState::default();
        second.set("b", "topic".into(), "second".into());
        let mut left = first.clone();
        left.merge(second.clone()).unwrap();
        let mut right = second;
        right.merge(first).unwrap();
        assert_eq!(left.visible_board(), right.visible_board());
        assert_eq!(left.board_value("topic"), Some("second"));
        left.delete("a", "topic".into());
        right.merge(left.clone()).unwrap();
        assert_eq!(right.board_value("topic"), None);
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
        state.format = 2;
        assert!(state.validate().is_err());
    }
}
