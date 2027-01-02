//! Message a saved session using the capabilities in `aigit agent sessions`.
//! Check the address and the queue receipt before reporting acceptance.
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
        let idle = entry["phase"] == "idle";
        let can = entry["can"].as_array()?;
        if entry["phase"] == "ended" {
            return None;
        }
        Some(if can.iter().any(|a| a == "interrupt") {
            Self::SteerOrQueue { idle }
        } else {
            Self::Queue { idle }
        })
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
        self.send_keyed(cwd, agent, session, text, "cli", "")
    }

    pub fn send_keyed(
        self,
        cwd: &Path,
        agent: &str,
        session: &str,
        text: &str,
        from: &str,
        key: &str,
    ) -> SessionReport {
        let (when, route) = match self {
            Self::Unsupported => {
                return report(
                    json!({"ok":false,"error":"steer_unsupported"}),
                    false,
                    SessionRoute::Steer,
                    None,
                );
            }
            Self::Steer => (json!("interrupt"), SessionRoute::Steer),
            Self::Queue { .. } => (json!(["next", "idle"]), SessionRoute::Queue),
            Self::SteerOrQueue { .. } => {
                (json!(["interrupt", "next", "idle"]), SessionRoute::Queue)
            }
        };
        let address = format!("{agent}/{session}");
        let mut params = json!({"to":address,"when":when,"text":text,"from":from});
        if !key.is_empty() {
            params["key"] = json!(key)
        }
        let input = params.to_string();
        let answer: Value = super::run(
            cwd,
            &["agent", "say", "--input", "--json"],
            Some(input.as_bytes()),
        )
        .and_then(|out| serde_json::from_slice(&out.stdout).ok())
        .unwrap_or(Value::Null);
        let item = &answer["messages"][0];
        let accepted = item["to"] == address
            && item["id"].is_string()
            && matches!(
                item["state"].as_str(),
                Some("waiting" | "sending" | "delivered")
            );
        let route = if accepted && item["state"] != "delivered" {
            SessionRoute::Queue
        } else {
            route
        };
        report(answer, accepted, route, None)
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
    fn absent_receipt_is_uncertain() {
        assert_eq!(
            report(json!({"ok":true}), false, SessionRoute::Queue, None).outcome,
            SessionOutcome::Uncertain
        );
    }
}
