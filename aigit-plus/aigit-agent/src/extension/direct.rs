//! Explicit messages to an existing session. No directory notes or automatic retries.

use super::{
    process::{self, CallError},
    selected_cached, wake,
};
use crate::contract::{CONTRACT_VERSION, SteerOutcome, WakeCall, WakeOutcome};
use aigit_host_kit::wire::{SteerResponse, WakeRequest};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Delivery {
    Queue,
    Steer,
}

#[derive(Deserialize)]
pub(crate) struct SessionMessage {
    pub version: u32,
    pub id: String,
    pub session: String,
    pub text: String,
    pub turn: Option<String>,
}

pub fn queue(input: impl Read) -> Value {
    from_input(input, Delivery::Queue)
}

pub fn steer(input: impl Read) -> Value {
    from_input(input, Delivery::Steer)
}

fn from_input(input: impl Read, delivery: Delivery) -> Value {
    match serde_json::from_reader::<_, SessionMessage>(input) {
        Ok(request) => request.send(delivery),
        Err(_) => json!({"ok":false,"error":"protocol","message":"会话消息格式无效"}),
    }
}

impl SessionMessage {
    pub(crate) fn send(&self, delivery: Delivery) -> Value {
        if self.version != CONTRACT_VERSION
            || self.id.trim().is_empty()
            || self.session.trim().is_empty()
            || self.text.trim().is_empty()
        {
            return json!({"ok":false,"error":"protocol","message":"需要有效的版本、宿主名、会话号和正文"});
        }
        if self
            .turn
            .as_ref()
            .is_some_and(|turn| delivery != Delivery::Steer || turn.trim().is_empty())
        {
            return json!({"ok":false,"error":"protocol","message":"只有 steer 接受回合号，回合号须非空"});
        }
        let Ok(dir) = std::env::current_dir() else {
            return json!({"ok":false,"error":"io","message":"无法取得当前目录"});
        };
        let call = WakeCall {
            session: &self.session,
            dir: &dir,
            address: None,
            text: &self.text,
        };
        match delivery {
            Delivery::Queue => match wake::deliver(&self.id, "queue", &call) {
                WakeOutcome::Delivered => json!({"ok":true,"queued":true}),
                WakeOutcome::Failed(why) => {
                    json!({"ok":false,"error":"queue_failed","message":why})
                }
                WakeOutcome::Unconfirmed(why) => {
                    json!({"ok":false,"error":"uncertain","message":why})
                }
            },
            Delivery::Steer => match self.steer(&call) {
                SteerOutcome::Delivered { interrupted, turn } => {
                    json!({"ok":true,"steered":true,"interrupted":interrupted,"turn":turn})
                }
                SteerOutcome::Failed { error, message } => {
                    json!({"ok":false,"error":error,"message":message})
                }
                SteerOutcome::Uncertain { message, turn } => {
                    let mut answer = json!({"ok":false,"error":"uncertain","message":message});
                    if let Some(turn) = turn {
                        answer["turn"] = json!(turn);
                    }
                    answer
                }
            },
        }
    }

    fn steer(&self, call: &WakeCall) -> SteerOutcome {
        let program = match selected_cached(call.dir, &self.id) {
            Ok(path) => path,
            Err(why) => return SteerOutcome::failed("host_unavailable", why),
        };
        let metadata: Value = match process::query(&program, "metadata", call.dir) {
            Ok(reply) => reply,
            Err(why) => return SteerOutcome::failed("host_metadata_failed", why),
        };
        if metadata["version"] != CONTRACT_VERSION || metadata["id"] != self.id {
            return SteerOutcome::failed("protocol", "宿主声明的版本或宿主名不匹配");
        }
        if metadata["session_steer"] != true || metadata["session_interrupt"] != true {
            return SteerOutcome::failed(
                "steer_unsupported",
                format!("宿主 {} 不支持停下当前回合后在原会话插话", self.id),
            );
        }
        let mut frame = WakeRequest::new(&self.id, call);
        frame.turn.clone_from(&self.turn);
        match process::invoke_typed(&program, "steer", call.dir, &frame) {
            Ok(reply) => self.confirm(reply),
            Err(CallError::NotSent(why)) => SteerOutcome::failed("not_sent", why),
            Err(CallError::Started(message)) => SteerOutcome::Uncertain {
                message,
                turn: None,
            },
        }
    }

    fn confirm(&self, reply: SteerResponse) -> SteerOutcome {
        if reply.version != CONTRACT_VERSION || reply.id != self.id {
            return SteerOutcome::Uncertain {
                message: "插话回执的版本或宿主名不匹配".into(),
                turn: None,
            };
        }
        if let SteerOutcome::Delivered { interrupted, turn } = &reply.result
            && (turn.trim().is_empty()
                || interrupted.trim().is_empty()
                || interrupted == turn
                || self
                    .turn
                    .as_ref()
                    .is_some_and(|expected| interrupted != expected))
        {
            return SteerOutcome::Uncertain {
                message: "宿主没有确认停下的回合和接收消息的新回合".into(),
                turn: None,
            };
        }
        reply.result
    }
}
