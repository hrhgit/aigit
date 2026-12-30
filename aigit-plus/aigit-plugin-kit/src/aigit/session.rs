//! Message a saved session using the capabilities in `aigit agent sessions`.
//! Explicit `host steer` and `host queue` keep their single-operation semantics.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionDelivery {
    Steer,
    Queue { idle: bool },
    SteerOrQueue { idle: bool },
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SessionOutcome {
    Steered,
    Queued,
    Failed,
    Uncertain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRoute {
    Steer,
    Queue,
    NextTool,
    Tell,
}

impl SessionRoute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Steer => "steer",
            Self::Queue => "queue",
            Self::NextTool => "next_tool",
            Self::Tell => "tell",
        }
    }
}

impl std::str::FromStr for SessionRoute {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "steer" => Ok(Self::Steer),
            "queue" => Ok(Self::Queue),
            "next_tool" => Ok(Self::NextTool),
            "tell" => Ok(Self::Tell),
            _ => Err(()),
        }
    }
}

#[derive(Debug)]
pub struct SessionReport {
    pub outcome: SessionOutcome,
    pub route: SessionRoute,
    pub answer: Value,
    /// Why native steering could not be used before trying another route.
    pub steer_error: Option<String>,
}

impl SessionDelivery {
    pub fn from_session(entry: &Value) -> Option<Self> {
        if entry["archived"] == true {
            return None;
        }
        let idle = entry["ended_at"].is_i64() || entry["idle_since"].is_i64();
        match (
            entry["session_steer"] == true,
            entry["session_queue"] == true,
        ) {
            (true, true) => Some(Self::SteerOrQueue { idle }),
            (true, false) => Some(Self::Steer),
            (false, true) => Some(Self::Queue { idle }),
            (false, false) if !idle => Some(Self::Unsupported),
            (false, false) => None,
        }
    }

    /// A live directory takes precedence over a saved, possibly ended session.
    pub fn for_live(saved: Option<Self>, busy: bool) -> Option<Self> {
        match (saved, busy) {
            (Some(Self::SteerOrQueue { .. } | Self::Steer), true) => Some(Self::Steer),
            (_, true) => Some(Self::Unsupported),
            (Some(Self::SteerOrQueue { .. }), false) => Some(Self::SteerOrQueue { idle: true }),
            (Some(Self::Queue { .. }), false) => Some(Self::Queue { idle: true }),
            (Some(Self::Unsupported), false) => None,
            (saved, false) => saved,
        }
    }

    pub fn send(self, cwd: &Path, agent: &str, session: &str, text: &str) -> SessionReport {
        let input = json!({"version":1,"id":agent,"session":session,"text":text}).to_string();
        self.send_with(|operation| {
            super::run(
                cwd,
                &["agent", "host", operation, "--json"],
                Some(input.as_bytes()),
            )
            .and_then(|out| serde_json::from_slice(&out.stdout).ok())
            .unwrap_or(Value::Null)
        })
    }

    fn send_with(self, mut invoke: impl FnMut(&str) -> Value) -> SessionReport {
        if matches!(self, Self::Unsupported | Self::Queue { idle: false }) {
            return report(
                json!({"ok":false,"error":"steer_unsupported","message":"宿主不支持停下当前回合，插话失败"}),
                false,
                SessionRoute::Steer,
                None,
            );
        }
        let mut steer_error = None;
        if !matches!(self, Self::Queue { .. }) {
            let answer = invoke("steer");
            let error = answer["error"].as_str();
            let can_queue = match self {
                Self::SteerOrQueue { idle } => {
                    error == Some("no_active_turn") || idle && error == Some("server_unavailable")
                }
                _ => false,
            };
            if answer["ok"] != false || !can_queue {
                let confirmed = answer["steered"] == true
                    && answer["interrupted"]
                        .as_str()
                        .is_some_and(|id| !id.trim().is_empty())
                    && answer["turn"]
                        .as_str()
                        .is_some_and(|id| !id.trim().is_empty())
                    && answer["turn"] != answer["interrupted"];
                return report(answer, confirmed, SessionRoute::Steer, None);
            }
            steer_error = error.map(str::to_owned);
        }
        let answer = invoke("queue");
        let confirmed = answer["queued"] == true;
        report(answer, confirmed, SessionRoute::Queue, steer_error)
    }
}

fn report(
    answer: Value,
    confirmed: bool,
    route: SessionRoute,
    steer_error: Option<String>,
) -> SessionReport {
    let outcome = match (answer["ok"].as_bool(), answer["error"].as_str()) {
        (Some(true), _) if confirmed => match route {
            SessionRoute::Steer => SessionOutcome::Steered,
            SessionRoute::NextTool | SessionRoute::Tell => unreachable!(),
            SessionRoute::Queue => SessionOutcome::Queued,
        },
        (Some(false), Some(code)) if !code.is_empty() && code != "uncertain" => {
            SessionOutcome::Failed
        }
        _ => SessionOutcome::Uncertain,
    };
    SessionReport {
        outcome,
        route,
        answer,
        steer_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_session_capabilities_and_live_status() {
        for (steer, queue, expected) in [
            (
                true,
                true,
                Some(SessionDelivery::SteerOrQueue { idle: false }),
            ),
            (true, false, Some(SessionDelivery::Steer)),
            (false, true, Some(SessionDelivery::Queue { idle: false })),
            (false, false, Some(SessionDelivery::Unsupported)),
        ] {
            let mut row = json!({"session_steer":steer,"session_queue":queue});
            assert_eq!(SessionDelivery::from_session(&row), expected);
            let idle = SessionDelivery::for_live(expected, false);
            row["ended_at"] = json!(123);
            let saved = SessionDelivery::from_session(&row);
            assert_eq!(idle, saved);
            if steer && queue {
                assert_eq!(saved, Some(SessionDelivery::SteerOrQueue { idle: true }));
            }
            let busy = SessionDelivery::for_live(saved, true);
            assert_eq!(
                busy,
                Some(if steer {
                    SessionDelivery::Steer
                } else {
                    SessionDelivery::Unsupported
                })
            );
            row["archived"] = json!(true);
            assert_eq!(SessionDelivery::from_session(&row), None);
        }
    }

    #[test]
    fn confirmed_steer_refusal_and_missing_reply_never_enqueue() {
        for (answer, expected) in [
            (
                json!({"ok":true,"steered":true,"interrupted":"t1","turn":"t2"}),
                SessionOutcome::Steered,
            ),
            (
                json!({"ok":false,"error":"interrupt_rejected"}),
                SessionOutcome::Failed,
            ),
            (
                json!({"ok":false,"error":"turn_changed"}),
                SessionOutcome::Failed,
            ),
            (
                json!({"ok":false,"error":"protocol"}),
                SessionOutcome::Failed,
            ),
            (
                json!({"ok":false,"error":"server_unavailable"}),
                SessionOutcome::Failed,
            ),
            (
                json!({"ok":false,"error":"uncertain"}),
                SessionOutcome::Uncertain,
            ),
            (
                json!({"ok":true,"steered":true,"turn":"t1"}),
                SessionOutcome::Uncertain,
            ),
            (Value::Null, SessionOutcome::Uncertain),
        ] {
            let result = SessionDelivery::SteerOrQueue { idle: false }.send_with(|op| {
                assert_eq!(op, "steer");
                answer.clone()
            });
            assert_eq!(result.outcome, expected);
            assert_eq!(result.answer, answer);
            assert!(result.steer_error.is_none());
        }
    }

    #[test]
    fn only_idle_sessions_can_queue_after_a_definite_miss() {
        for (code, idle) in [("no_active_turn", false), ("server_unavailable", true)] {
            for (answer, expected) in [
                (json!({"ok":true, "queued":true}), SessionOutcome::Queued),
                (
                    json!({"ok":false,"error":"queue_failed"}),
                    SessionOutcome::Failed,
                ),
                (
                    json!({"ok":false,"error":"uncertain"}),
                    SessionOutcome::Uncertain,
                ),
                (Value::Null, SessionOutcome::Uncertain),
            ] {
                let mut ops = vec![];
                let result = SessionDelivery::SteerOrQueue { idle }.send_with(|op| {
                    ops.push(op.to_owned());
                    if op == "steer" {
                        json!({"ok":false, "error":code})
                    } else {
                        answer.clone()
                    }
                });
                assert_eq!(ops, ["steer", "queue"]);
                assert_eq!(result.steer_error.as_deref(), Some(code));
                assert_eq!(result.outcome, expected);
                assert_eq!(result.answer, answer);
            }
        }
    }

    #[test]
    fn single_capability_hosts_use_only_the_declared_operation() {
        let result = SessionDelivery::Queue { idle: true }.send_with(|op| {
            assert_eq!(op, "queue");
            json!({"ok":true,"queued":true})
        });
        assert_eq!(result.outcome, SessionOutcome::Queued);
        let result = SessionDelivery::Steer.send_with(|op| {
            assert_eq!(op, "steer");
            json!({"ok":false,"error":"no_active_turn"})
        });
        assert_eq!(result.outcome, SessionOutcome::Failed);
    }
}
