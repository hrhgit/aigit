//! Message a saved session using the capabilities in `aigit agent sessions`.
//! Explicit `host steer` and `host queue` keep their single-operation semantics.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionDelivery {
    Steer,
    Queue,
    SteerOrQueue,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SessionOutcome {
    Steered,
    HookAccepted,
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
        match (
            entry["session_steer"] == true,
            entry["session_queue"] == true,
        ) {
            (true, true) => Some(Self::SteerOrQueue),
            (true, false) => Some(Self::Steer),
            (false, true) => Some(Self::Queue),
            (false, false) => None,
        }
    }

    pub fn send(self, cwd: &Path, agent: &str, session: &str, text: &str) -> SessionReport {
        self.send_with_hook(cwd, agent, session, text, None)
    }

    /// Only offer an active-session hook after a definite connection failure.
    pub fn send_with_hook(
        self,
        cwd: &Path,
        agent: &str,
        session: &str,
        text: &str,
        hook: Option<&crate::tell::TellReq<'_>>,
    ) -> SessionReport {
        let input = json!({"version":1,"id":agent,"session":session,"text":text}).to_string();
        self.send_with(
            || hook.map(|req| crate::tell::send_tell(cwd, req).answer),
            |operation| {
                super::run(
                    cwd,
                    &["agent", "host", operation, "--json"],
                    Some(input.as_bytes()),
                )
                .and_then(|out| serde_json::from_slice(&out.stdout).ok())
                .unwrap_or(Value::Null)
            },
        )
    }

    fn send_with(
        self,
        offer_hook: impl FnOnce() -> Option<Value>,
        mut invoke: impl FnMut(&str) -> Value,
    ) -> SessionReport {
        let mut steer_error = None;
        if self != Self::Queue {
            let answer = invoke("steer");
            // Only a definite miss allows a second operation. A lost reply may
            // mean that the active turn already received this exact message.
            match (self, answer["ok"].as_bool(), answer["error"].as_str()) {
                (
                    Self::SteerOrQueue,
                    Some(false),
                    Some(code @ ("no_active_turn" | "turn_changed" | "server_unavailable")),
                ) => {
                    steer_error = Some(code.to_owned());
                }
                _ => {
                    let confirmed = answer["steered"] == true
                        && answer["turn"]
                            .as_str()
                            .is_some_and(|turn| !turn.trim().is_empty());
                    return report(answer, confirmed, SessionRoute::Steer, None);
                }
            }
        }
        if steer_error.as_deref() == Some("server_unavailable")
            && let Some(answer) = offer_hook()
        {
            // A missing reply could mean the note is already stored. Only an
            // explicit refusal before acceptance permits a second delivery.
            let declined = answer["ok"] == false
                && matches!(
                    answer["error"].as_str(),
                    Some("not_active" | "usage" | "not_aigit")
                );
            if !declined {
                let accepted = answer["next_tool"] == true;
                return report(answer, accepted, SessionRoute::NextTool, steer_error);
            }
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
            SessionRoute::NextTool | SessionRoute::Tell => SessionOutcome::HookAccepted,
            SessionRoute::Queue => SessionOutcome::Queued,
        },
        (Some(false), Some("state")) if route == SessionRoute::NextTool => {
            SessionOutcome::Uncertain
        }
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
    fn saved_session_capabilities_are_independent_of_idle_time_and_directory() {
        for (steer, queue, expected) in [
            (true, true, Some(SessionDelivery::SteerOrQueue)),
            (true, false, Some(SessionDelivery::Steer)),
            (false, true, Some(SessionDelivery::Queue)),
            (false, false, None),
        ] {
            let mut row = json!({"session_steer":steer,"session_queue":queue});
            assert_eq!(SessionDelivery::from_session(&row), expected);
            row["idle_since"] = json!(123);
            assert_eq!(SessionDelivery::from_session(&row), expected);
            row["archived"] = json!(true);
            assert_eq!(SessionDelivery::from_session(&row), None);
        }
    }

    #[test]
    fn confirmed_steer_refusal_and_missing_reply_never_enqueue() {
        for (answer, expected) in [
            (
                json!({"ok":true,"steered":true,"turn":"t"}),
                SessionOutcome::Steered,
            ),
            (
                json!({"ok":false,"error":"steer_rejected"}),
                SessionOutcome::Failed,
            ),
            (
                json!({"ok":false,"error":"protocol"}),
                SessionOutcome::Failed,
            ),
            (
                json!({"ok":false,"error":"uncertain"}),
                SessionOutcome::Uncertain,
            ),
            (json!({"ok":true,"steered":true}), SessionOutcome::Uncertain),
            (Value::Null, SessionOutcome::Uncertain),
        ] {
            let result = SessionDelivery::SteerOrQueue.send_with(
                || panic!("unexpected hook"),
                |op| {
                    assert_eq!(op, "steer");
                    answer.clone()
                },
            );
            assert_eq!(result.outcome, expected);
            assert_eq!(result.answer, answer);
            assert!(result.steer_error.is_none());
        }
    }

    #[test]
    fn a_definite_miss_queues_once_and_preserves_both_results() {
        for code in ["no_active_turn", "turn_changed", "server_unavailable"] {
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
                let result = SessionDelivery::SteerOrQueue.send_with(
                    || {
                        assert_eq!(code, "server_unavailable");
                        None
                    },
                    |op| {
                        ops.push(op.to_owned());
                        if op == "steer" {
                            json!({"ok":false, "error":code})
                        } else {
                            answer.clone()
                        }
                    },
                );
                assert_eq!(ops, ["steer", "queue"]);
                assert_eq!(result.steer_error.as_deref(), Some(code));
                assert_eq!(result.outcome, expected);
                assert_eq!(result.answer, answer);
            }
        }
    }

    #[test]
    fn only_unreachable_control_can_offer_a_tool_delivery_before_queueing() {
        for (reply, expected) in [
            (
                json!({"ok":true,"next_tool":true}),
                SessionOutcome::HookAccepted,
            ),
            (
                json!({"ok":false,"error":"not_active"}),
                SessionOutcome::Queued,
            ),
            (json!({"ok":false,"error":"usage"}), SessionOutcome::Queued),
            (Value::Null, SessionOutcome::Uncertain),
        ] {
            let mut ops = Vec::new();
            let result = SessionDelivery::SteerOrQueue.send_with(
                || Some(reply),
                |op| {
                    ops.push(op.to_owned());
                    if op == "steer" {
                        json!({"ok":false,"error":"server_unavailable"})
                    } else {
                        json!({"ok":true,"queued":true})
                    }
                },
            );
            assert_eq!(result.outcome, expected);
            assert_eq!(result.steer_error.as_deref(), Some("server_unavailable"));
            assert_eq!(
                ops.iter().any(|op| op == "queue"),
                expected == SessionOutcome::Queued
            );
        }
    }

    #[test]
    fn single_capability_hosts_use_only_the_declared_operation() {
        let result = SessionDelivery::Queue.send_with(
            || panic!("unexpected hook"),
            |op| {
                assert_eq!(op, "queue");
                json!({"ok":true,"queued":true})
            },
        );
        assert_eq!(result.outcome, SessionOutcome::Queued);
        let result = SessionDelivery::Steer.send_with(
            || panic!("unexpected hook"),
            |op| {
                assert_eq!(op, "steer");
                json!({"ok":false,"error":"no_active_turn"})
            },
        );
        assert_eq!(result.outcome, SessionOutcome::Failed);
    }
}
