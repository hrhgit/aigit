//! 黑板与消息插件共用的数据模型和确定性合并规则。
//!
//! 两个插件共用记录类型，但各自保存状态、事实引用和逻辑序号。这样只安装
//! 一个插件时，不会读写另一个插件的数据。

use serde::{Deserialize, Serialize};
use serde_json::Value;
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

/// 一条跨机器消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub clock: u64,
    pub from_machine: String,
    pub from_agent: Option<String>,
    pub to_machine: String,
    pub to_agent: Option<String>,
    pub to_session: Option<String>,
    pub body: String,
    /// Fields introduced by newer protocol peers remain intact while relayed.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

impl Message {
    pub fn target_session(&self) -> Option<&str> {
        self.to_session.as_deref().or_else(|| {
            self.to_agent
                .as_deref()
                .and_then(|address| split_address(address).1)
        })
    }

    /// 会话号只在各自的宿主内有意义。只提供其中一项时，另一项不限。
    pub fn matches(&self, agent: &str, session: Option<&str>) -> bool {
        let address = self.to_agent.as_deref().map(split_address);
        address.is_none_or(|(host, _)| host == agent)
            && self
                .target_session()
                .zip(session)
                .is_none_or(|(id, current)| id == current)
    }
}

/// 一条已发现的会话元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub agent: String,
    pub session: String,
    pub dir: String,
    pub idle_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// 一台机器最近上报的会话列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub seen_at: i64,
    pub sessions: Vec<AgentSession>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// Models and reasoning levels available from one host on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// The latest capability report for one machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySnapshot {
    pub seen_at: i64,
    pub agents: BTreeMap<String, AgentCapabilities>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// 消息插件自己的状态文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageState {
    pub format: u32,
    pub clock: u64,
    pub messages: BTreeMap<String, Message>,
    /// Optional protocol data such as session directories and model lists.
    /// Keeping it opaque lets peers with a narrower schema relay it unchanged.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

impl Default for MessageState {
    fn default() -> Self {
        Self {
            format: MESSAGE_FORMAT,
            clock: 0,
            messages: BTreeMap::new(),
            extensions: BTreeMap::new(),
        }
    }
}

impl MessageState {
    pub fn validate(&self) -> Result<(), String> {
        if self.format != MESSAGE_FORMAT {
            return Err(format!("消息数据格式 {} 不受支持", self.format));
        }
        for (id, message) in &self.messages {
            if id != &message.id
                || id != &message_id(&message.from_machine, message.clock)
                || message.from_machine.is_empty()
                || message.clock == 0
                || message.clock > self.clock
                || message.to_machine.is_empty()
            {
                return Err("消息编号与发送方信息不一致".into());
            }
        }
        for (machine, snapshot) in &self.sessions() {
            if machine.is_empty()
                || snapshot.seen_at <= 0
                || snapshot.sessions.iter().any(|session| {
                    session.agent.is_empty() || session.session.is_empty() || session.dir.is_empty()
                })
            {
                return Err("会话列表快照信息不完整".into());
            }
        }
        for (machine, snapshot) in &self.capabilities() {
            if machine.is_empty()
                || snapshot.seen_at <= 0
                || snapshot.agents.iter().any(|(agent, capabilities)| {
                    agent.is_empty()
                        || capabilities.models.iter().any(String::is_empty)
                        || capabilities.reasoning_efforts.iter().any(String::is_empty)
                })
            {
                return Err("模型能力快照信息不完整".into());
            }
        }
        Ok(())
    }

    pub fn sessions(&self) -> BTreeMap<String, SessionSnapshot> {
        self.extension("sessions")
    }

    pub fn capabilities(&self) -> BTreeMap<String, CapabilitySnapshot> {
        self.extension("capabilities")
    }

    fn extension<T: serde::de::DeserializeOwned + Default>(&self, key: &str) -> T {
        self.extensions
            .get(key)
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default()
    }

    pub fn set_sessions(&mut self, machine: String, sessions: Vec<AgentSession>, seen_at: i64) {
        let capabilities = self
            .capabilities()
            .get(&machine)
            .map(|snapshot| snapshot.agents.clone())
            .unwrap_or_default();
        self.set_sessions_with_capabilities(machine, sessions, capabilities, seen_at);
    }

    pub fn set_sessions_with_capabilities(
        &mut self,
        machine: String,
        sessions: Vec<AgentSession>,
        capabilities: BTreeMap<String, AgentCapabilities>,
        seen_at: i64,
    ) {
        let mut sessions_by_machine = self.sessions();
        let mut capabilities_by_machine = self.capabilities();
        if sessions_by_machine
            .get(&machine)
            .is_some_and(|current| current.sessions == sessions)
            && capabilities_by_machine
                .get(&machine)
                .is_some_and(|current| current.agents == capabilities)
        {
            return;
        }
        let seen_at = sessions_by_machine
            .get(&machine)
            .map_or(seen_at, |current| {
                seen_at.max(current.seen_at.saturating_add(1))
            });
        sessions_by_machine.insert(
            machine.clone(),
            SessionSnapshot {
                seen_at,
                sessions,
                extensions: BTreeMap::new(),
            },
        );
        capabilities_by_machine.insert(
            machine,
            CapabilitySnapshot {
                seen_at,
                agents: capabilities,
                extensions: BTreeMap::new(),
            },
        );
        self.extensions.insert(
            "sessions".into(),
            serde_json::to_value(sessions_by_machine).unwrap(),
        );
        self.extensions.insert(
            "capabilities".into(),
            serde_json::to_value(capabilities_by_machine).unwrap(),
        );
    }

    pub fn send(
        &mut self,
        from_machine: &str,
        from_agent: Option<String>,
        to_machine: String,
        to_agent: Option<String>,
        to_session: Option<String>,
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
            to_session,
            body,
            extensions: BTreeMap::new(),
        };
        self.messages.insert(message.id.clone(), message.clone());
        message
    }

    pub fn merge(&mut self, other: Self) -> Result<(), String> {
        other.validate()?;
        let other_sessions = other.sessions();
        let other_capabilities = other.capabilities();
        for (id, message) in other.messages {
            match self.messages.get(&id) {
                Some(old) if old != &message => return Err("同一消息编号对应不同内容".into()),
                Some(_) => {}
                None => {
                    self.messages.insert(id, message);
                }
            }
        }
        let mut sessions = self.sessions();
        for (machine, snapshot) in other_sessions {
            let replace = sessions.get(&machine).is_none_or(|current| {
                snapshot.seen_at > current.seen_at
                    || (snapshot.seen_at == current.seen_at
                        && serde_json::to_string(&snapshot).unwrap()
                            > serde_json::to_string(current).unwrap())
            });
            if replace {
                sessions.insert(machine, snapshot);
            }
        }
        let mut capabilities = self.capabilities();
        for (machine, snapshot) in other_capabilities {
            let replace = capabilities.get(&machine).is_none_or(|current| {
                snapshot.seen_at > current.seen_at
                    || (snapshot.seen_at == current.seen_at
                        && serde_json::to_string(&snapshot).unwrap()
                            > serde_json::to_string(current).unwrap())
            });
            if replace {
                capabilities.insert(machine, snapshot);
            }
        }
        if !sessions.is_empty() {
            self.extensions
                .insert("sessions".into(), serde_json::to_value(sessions).unwrap());
        }
        if !capabilities.is_empty() {
            self.extensions.insert(
                "capabilities".into(),
                serde_json::to_value(capabilities).unwrap(),
            );
        }
        self.clock = self.clock.max(other.clock);
        self.validate()
    }

    pub fn inbox(&self, machine: &str, agent: Option<&str>) -> Vec<&Message> {
        let filter = agent.map(split_address);
        self.messages
            .values()
            .filter(|message| {
                message.to_machine == machine
                    && filter.is_none_or(|(host, id)| message.matches(host, id))
            })
            .collect()
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }
}

pub fn split_address(address: &str) -> (&str, Option<&str>) {
    match address.split_once('/') {
        Some((host, id)) => (host, Some(id)),
        None => (address, None),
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
        first.set_sessions(
            "machine-a".into(),
            vec![AgentSession {
                agent: "codex".into(),
                session: "session-a".into(),
                dir: "/work/a".into(),
                idle_since: Some(10),
                title: None,
            }],
            100,
        );
        let mut second = MessageState::default();
        second.set_sessions(
            "machine-a".into(),
            vec![AgentSession {
                agent: "claude".into(),
                session: "session-b".into(),
                dir: "/work/b".into(),
                idle_since: None,
                title: None,
            }],
            101,
        );
        let mut left = first.clone();
        left.merge(second.clone()).unwrap();
        let mut right = second;
        right.merge(first).unwrap();
        assert_eq!(left.sessions, right.sessions);
        assert_eq!(left.sessions["machine-a"].sessions[0].session, "session-b");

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
        let old = r#"{"format":1,"clock":0,"messages":{}}"#;
        let state: MessageState = serde_json::from_str(old).unwrap();
        assert!(state.sessions.is_empty());
        state.validate().unwrap();
    }

    #[test]
    fn board_and_message_states_have_separate_shapes() {
        let board = serde_json::to_value(BoardState::default()).unwrap();
        let messages = serde_json::to_value(MessageState::default()).unwrap();
        assert!(serde_json::from_value::<MessageState>(board).is_err());
        assert!(serde_json::from_value::<BoardState>(messages).is_err());

        let mut board = BoardState::default();
        board.format = 99;
        let mut messages = MessageState::default();
        messages.format = 99;
        assert!(board.validate().is_err());
        assert!(messages.validate().is_err());
    }
}
