//! The adapter plans the native command. The caller runs it in the terminal.

use aigit_plugin_kit::platform;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct LaunchRequest {
    pub session: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    /// Run the prompt to completion without a terminal, with every permission granted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattended: bool,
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

/// Resolve a native CLI for a launch plan. On Windows use its executable
/// directly so the argument list does not go through a batch launcher.
pub fn native_program(name: &str) -> Result<String, LaunchError> {
    let executable = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    platform::on_path(&executable)
        .filter(|path| {
            !cfg!(windows)
                || path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
        .and_then(|path| path.into_os_string().into_string().ok())
        .ok_or_else(|| {
            LaunchError::new(
                "host_program_unavailable",
                format!("在 PATH 上找不到可直接运行的 {executable}"),
            )
        })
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
