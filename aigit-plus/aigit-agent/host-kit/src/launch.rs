//! The adapter plans the native command. The caller runs it in the terminal.

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct LaunchRequest {
    pub session: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LaunchPlan {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug)]
pub struct LaunchError {
    pub code: String,
    pub message: String,
}

impl LaunchError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct LaunchFrame {
    pub version: u32,
    pub id: String,
    #[serde(flatten)]
    pub request: LaunchRequest,
}

/// Recognize a canonical UUID so a native resume argument cannot become a title.
pub fn is_session_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}
