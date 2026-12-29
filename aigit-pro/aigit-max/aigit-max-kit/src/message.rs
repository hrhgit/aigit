//! 基础消息与可选信息的同步。合并时不依赖任何一种目录的具体内容。
use crate::{MESSAGE_FORMAT, message_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};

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
    /// 单条消息的附加说明。转发时保留，不参与去重和收件确认。
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// 老收件机将按带前缀的会话号查找，避免错把文件提醒当成立即插话。
const NOTE_SESSION: &str = "@note:v1:";

impl Message {
    pub fn note(&self) -> Option<&Value> {
        self.to_session.as_deref()?.strip_prefix(NOTE_SESSION)?;
        self.extensions.get("note_v1")
    }

    pub fn attach_note(&mut self, paths: &[String], todo: bool) {
        let session = self.target_session().expect("notes require a session");
        self.to_session = Some(format!("{NOTE_SESSION}{session}"));
        if let Some(address) = self.to_agent.as_deref() {
            self.to_agent = Some(split_address(address).0.to_owned());
        }
        self.extensions.insert(
            "note_v1".into(),
            serde_json::json!({"paths":paths,"todo":todo}),
        );
    }

    pub fn same_message(&self, other: &Self) -> bool {
        self.id == other.id
            && self.clock == other.clock
            && self.from_machine == other.from_machine
            && self.from_agent == other.from_agent
            && self.to_machine == other.to_machine
            && self.to_agent == other.to_agent
            && self.to_session == other.to_session
            && self.body == other.body
            && self.note() == other.note()
    }

    pub fn target_session(&self) -> Option<&str> {
        if self.note().is_some() {
            return self.to_session.as_deref()?.strip_prefix(NOTE_SESSION);
        }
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

/// 消息插件自己的状态文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageState {
    pub format: u32,
    pub clock: u64,
    pub messages: BTreeMap<String, Message>,
    /// 可选信息原样保存。只有需要查询目录的调用方才解释其中的内容。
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
        Ok(())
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
        for (id, message) in other.messages {
            match self.messages.get_mut(&id) {
                Some(old) if !old.same_message(&message) => {
                    return Err("同一消息编号对应不同内容".into());
                }
                Some(old) => merge_fields(&mut old.extensions, message.extensions, merge_value),
                None => {
                    self.messages.insert(id, message);
                }
            }
        }
        merge_fields(&mut self.extensions, other.extensions, merge_reports);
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

fn merge_fields(
    fields: &mut BTreeMap<String, Value>,
    incoming: BTreeMap<String, Value>,
    combine: fn(&mut Value, Value),
) {
    for (name, value) in incoming {
        match fields.entry(name) {
            Entry::Vacant(entry) => {
                entry.insert(value);
            }
            Entry::Occupied(mut entry) => combine(entry.get_mut(), value),
        }
    }
}

// 顶层扩展以机器为单位。选取整份报告，不能拼接出机器从未发布过的内容。
// 不认识的非对象值也能转发；同名冲突时优先保留按机器组织的报告。
fn merge_reports(current: &mut Value, incoming: Value) {
    use std::cmp::Ordering;
    let Value::Object(reports) = incoming else {
        if !current.is_object() {
            merge_value(current, incoming);
        }
        return;
    };
    let Some(existing) = current.as_object_mut() else {
        *current = Value::Object(reports);
        return;
    };
    let time = |report: &Value| report.get("seen_at").and_then(Value::as_i64);
    for (machine, report) in reports {
        match existing.get_mut(&machine) {
            None => {
                existing.insert(machine, report);
            }
            Some(old) => match time(&report).cmp(&time(old)) {
                Ordering::Greater => *old = report,
                Ordering::Equal => merge_value(old, report),
                Ordering::Less => {}
            },
        }
    }
}

// 同一项无法区分先后时按稳定的 JSON 顺序取舍。相同内容不重复编码。
fn merge_value(current: &mut Value, incoming: Value) {
    if *current == incoming {
        return;
    }
    let encoded = |value: &Value| value.to_string();
    if encoded(&incoming) > encoded(current) {
        *current = incoming;
    }
}
