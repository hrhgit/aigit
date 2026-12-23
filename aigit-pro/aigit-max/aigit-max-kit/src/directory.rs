//! 按需解读会话和能力目录。原始快照始终保存在消息状态中。
use crate::MessageState;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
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

#[derive(Debug, Default)]
pub struct Directory {
    pub sessions: BTreeMap<String, SessionSnapshot>,
    pub capabilities: BTreeMap<String, CapabilitySnapshot>,
    pub errors: Vec<DirectoryError>,
}

#[derive(Debug, Serialize)]
pub struct DirectoryError {
    pub extension: &'static str,
    pub machine: Option<String>,
}

const SESSIONS: &str = "sessions";
const CAPABILITIES: &str = "capabilities";

impl MessageState {
    pub fn directory(&self) -> Directory {
        let mut errors = Vec::new();
        let sessions = self.reports(SESSIONS, &mut errors, |snapshot: &SessionSnapshot| {
            snapshot.seen_at > 0
                && snapshot.sessions.iter().all(|entry| {
                    !entry.agent.is_empty() && !entry.session.is_empty() && !entry.dir.is_empty()
                })
        });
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
        Directory {
            sessions,
            capabilities,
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
