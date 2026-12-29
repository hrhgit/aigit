//! 按需解读会话、能力和请求目录。原始快照始终保存在消息状态中。
use crate::MessageState;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// 一条已发现的会话元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSession {
    pub agent: String,
    pub session: String,
    pub dir: String,
    pub idle_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// 一台机器最近上报的会话列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub seen_at: i64,
    pub sessions: Vec<AgentSession>,
}

/// 收件机主动公布的默认类型。清除配置也要上报，覆盖其他机器上的旧值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultAgentSnapshot {
    pub seen_at: i64,
    pub agent: Option<String>,
}

pub fn valid_agent_type(agent: &str) -> bool {
    !agent.is_empty() && !agent.contains('/') && !agent.contains(char::is_whitespace)
}

/// Models and reasoning levels available from one host on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
}

/// The latest capability report for one machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySnapshot {
    pub seen_at: i64,
    pub agents: BTreeMap<String, AgentCapabilities>,
}

/// 请求的基本信息。旧的发布方仍可只提供这些字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurn {
    pub agent: String,
    pub session: String,
    pub start: u64,
    pub end: Option<u64>,
    pub state: TurnState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnState {
    Running,
    Waiting,
    Done,
    Failed,
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedTurn {
    #[serde(flatten)]
    pub turn: AgentTurn,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_cut: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_cut: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSnapshot {
    pub seen_at: i64,
    pub turns: Vec<SharedTurn>,
}

#[derive(Debug, Default)]
pub struct Directory {
    pub sessions: BTreeMap<String, SessionSnapshot>,
    pub default_agents: BTreeMap<String, DefaultAgentSnapshot>,
    pub capabilities: BTreeMap<String, CapabilitySnapshot>,
    pub turns: BTreeMap<String, TurnSnapshot>,
    pub errors: Vec<DirectoryError>,
}

#[derive(Debug, Serialize)]
pub struct DirectoryError {
    pub extension: &'static str,
    pub machine: Option<String>,
}

const SESSIONS: &str = "sessions";
const DEFAULT_AGENTS: &str = "default_agents";
const CAPABILITIES: &str = "capabilities";
const TURNS: &str = "turns";

impl MessageState {
    pub fn directory(&self) -> Directory {
        let mut errors = Vec::new();
        let sessions = self.reports(SESSIONS, &mut errors, |snapshot: &SessionSnapshot| {
            snapshot.seen_at > 0
                && snapshot.sessions.iter().all(|entry| {
                    !entry.agent.is_empty() && !entry.session.is_empty() && !entry.dir.is_empty()
                })
        });
        let default_agents = self.reports(
            DEFAULT_AGENTS,
            &mut errors,
            |snapshot: &DefaultAgentSnapshot| {
                snapshot.seen_at > 0 && snapshot.agent.as_deref().is_none_or(valid_agent_type)
            },
        );
        let capabilities = self.reports(
            CAPABILITIES,
            &mut errors,
            |snapshot: &CapabilitySnapshot| {
                snapshot.seen_at > 0
                    && snapshot.agents.iter().all(|(agent, caps)| {
                        !agent.is_empty()
                            && !caps.models.iter().any(String::is_empty)
                            && !caps.reasoning_efforts.iter().any(String::is_empty)
                    })
            },
        );
        let turns = self.reports(TURNS, &mut errors, |snapshot: &TurnSnapshot| {
            snapshot.seen_at > 0
                && snapshot
                    .turns
                    .iter()
                    .all(|entry| !entry.turn.agent.is_empty() && !entry.turn.session.is_empty())
        });
        Directory {
            sessions,
            default_agents,
            capabilities,
            turns,
            errors,
        }
    }

    fn reports<T: DeserializeOwned>(
        &self,
        extension: &'static str,
        errors: &mut Vec<DirectoryError>,
        valid: impl Fn(&T) -> bool,
    ) -> BTreeMap<String, T> {
        let mut reports = BTreeMap::new();
        let Some(raw) = self.extensions.get(extension) else {
            return reports;
        };
        let Some(entries) = raw.as_object() else {
            errors.push(DirectoryError {
                extension,
                machine: None,
            });
            return reports;
        };
        for (machine, value) in entries {
            match T::deserialize(value) {
                Ok(snapshot) if !machine.is_empty() && valid(&snapshot) => {
                    reports.insert(machine.clone(), snapshot);
                }
                _ => errors.push(DirectoryError {
                    extension,
                    machine: Some(machine.clone()),
                }),
            }
        }
        reports
    }

    pub fn update_sessions(
        &mut self,
        machine: &str,
        now: i64,
        update: impl FnOnce(&[AgentSession]) -> Vec<AgentSession>,
    ) {
        self.update_report::<Vec<AgentSession>>(SESSIONS, "sessions", machine, now, |previous| {
            update(previous)
        });
    }

    pub fn update_default_agent(&mut self, machine: &str, now: i64, agent: Option<String>) {
        self.update_report(DEFAULT_AGENTS, "agent", machine, now, |_| agent);
    }

    pub fn update_turns(&mut self, machine: &str, now: i64, turns: Vec<AgentTurn>) {
        self.update_report(TURNS, "turns", machine, now, |_| turns);
    }

    pub fn update_history(&mut self, machine: &str, now: i64, turns: Vec<SharedTurn>) {
        self.update_report(TURNS, "turns", machine, now, |_| turns);
    }

    /// 宿主会话或消息号对应的记录。保留其他条目和机器的原始值。
    pub fn update_entries(
        &mut self,
        extension: &str,
        machine: &str,
        now: i64,
        update: impl FnOnce(&mut BTreeMap<String, Value>),
    ) {
        self.update_report::<BTreeMap<String, Value>>(
            extension,
            "entries",
            machine,
            now,
            |previous| {
                let mut entries = previous.clone();
                update(&mut entries);
                entries
            },
        );
    }

    pub fn entries(
        &self,
        extension: &str,
        machine: &str,
    ) -> Option<&serde_json::Map<String, Value>> {
        self.extensions
            .get(extension)?
            .get(machine)?
            .get("entries")?
            .as_object()
    }

    pub fn update_capabilities(
        &mut self,
        machine: &str,
        now: i64,
        update: impl FnOnce(&BTreeMap<String, AgentCapabilities>) -> BTreeMap<String, AgentCapabilities>,
    ) {
        self.update_report(CAPABILITIES, "agents", machine, now, update);
    }

    // 只刷新本机当前能读懂的报告。目录查询会列出无法解读的项目。
    // 各扩展单独计时，没有变化就保留整份原始数据（含陌生字段）。
    fn update_report<T: Default + DeserializeOwned + Serialize + PartialEq>(
        &mut self,
        extension: &str,
        field: &str,
        machine: &str,
        now: i64,
        update: impl FnOnce(&T) -> T,
    ) {
        let raw = self
            .extensions
            .entry(extension.to_owned())
            .or_insert_with(|| json!({}));
        let Some(reports) = raw.as_object_mut() else {
            return;
        };
        let Some(report) = reports.get_mut(machine) else {
            reports.insert(
                machine.to_owned(),
                json!({"seen_at": now, (field): update(&T::default())}),
            );
            return;
        };
        let (Some(seen_at), Some(value)) = (report["seen_at"].as_i64(), report.get(field)) else {
            return;
        };
        let Ok(previous) = T::deserialize(value) else {
            return;
        };
        let next = update(&previous);
        if previous == next {
            return;
        }
        report[field] = json!(next);
        report["seen_at"] = json!(now.max(seen_at.saturating_add(1)));
    }
}
