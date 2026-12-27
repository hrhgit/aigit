//! Messages shared by the Rust ends of the v1 host protocol.
//! Session bindings and the base's private wake state never go on this wire.

use crate::contract::{CONTRACT_VERSION, SteerOutcome, WakeCall, WakeOutcome};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lookup {
    Lineage,
    WakeAddress,
    EndedTools,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Ack {
    pub version: u32,
    pub written: bool,
}

#[derive(Deserialize, Serialize)]
pub struct WakeRequest {
    pub version: u32,
    pub id: String,
    pub session: String,
    pub dir: PathBuf,
    pub address: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
}

impl WakeRequest {
    pub fn new(id: &str, call: &WakeCall<'_>) -> Self {
        Self {
            version: CONTRACT_VERSION,
            id: id.to_owned(),
            session: call.session.to_owned(),
            dir: call.dir.to_owned(),
            address: call.address.map(str::to_owned),
            text: call.text.to_owned(),
            turn: None,
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct SteerResponse {
    pub version: u32,
    pub id: String,
    #[serde(flatten)]
    pub result: SteerOutcome,
}

#[derive(Deserialize, Serialize)]
pub struct WakeResponse {
    pub version: u32,
    pub id: String,
    pub outcome: String,
    pub message: String,
}

impl WakeResponse {
    pub fn new(id: &str, result: WakeOutcome) -> Self {
        let (outcome, message) = match result {
            WakeOutcome::Delivered => ("delivered", String::new()),
            WakeOutcome::Failed(why) => ("failed", why),
            WakeOutcome::Unconfirmed(why) => ("uncertain", why),
        };
        Self {
            version: CONTRACT_VERSION,
            id: id.to_owned(),
            outcome: outcome.to_owned(),
            message,
        }
    }
}
