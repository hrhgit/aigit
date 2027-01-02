//! Adapter side of the v1 batch setup protocol and shared setup primitives.

mod bundle;
mod exclude;
mod owned;

pub use bundle::{
    BundleState, dir_matches_marker, inspect_bundle, read_bundle_tree, remove_bundle,
    remove_marker, write_bundle, write_marker,
};
pub use exclude::update_exclude_root;
pub use owned::{
    Baseline, SETUP_OWNER, backup_unowned, baseline_owned, is_setup_owned, refresh_owned_under,
    removable_owned, revoke_owned, tracked_under, walk_host_files,
};

use aigit_plugin_kit::{aigit, git};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub use crate::ext_hosts::{Op, Scope};
pub struct Request {
    pub program: String,
    pub dirs: Vec<PathBuf>,
    pub op: Op,
    pub scope: Scope,
}
impl Request {
    pub fn global(&self) -> bool {
        self.scope == Scope::Global
    }
    pub fn removing(&self) -> bool {
        matches!(self.op, Op::RemovePlan | Op::Remove)
    }
    pub fn writes(&self) -> bool {
        matches!(self.op, Op::Install | Op::Remove)
    }
}

pub struct Report {
    pub message: String,
    pub items: Vec<Value>,
    pub affects: Vec<String>,
    pub notices: Vec<Notice>,
}

/// Adapter setup failure carrying whether state mutation had already begun.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupError {
    pub message: String,
    pub written: bool,
}

impl SetupError {
    pub fn preflight(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            written: false,
        }
    }

    pub fn after_write(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            written: true,
        }
    }
}

impl From<String> for SetupError {
    fn from(message: String) -> Self {
        Self::preflight(message)
    }
}

impl From<&str> for SetupError {
    fn from(message: &str) -> Self {
        Self::preflight(message)
    }
}

/// Host-specific manual action surfaced through the generic setup report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub code: String,
    pub message: String,
}

impl Notice {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
    pub fn is_valid(&self) -> bool {
        !self.code.trim().is_empty() && !self.message.trim().is_empty()
    }
}

pub struct HostOut {
    pub success: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn run_host_cmd(
    program: &Path,
    cwd: &Path,
    args: &[&str],
) -> std::result::Result<HostOut, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in git::LOCATION_VARS.iter().chain(aigit::HOOK_ENV_VARS.iter()) {
        cmd.env_remove(var);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("无法运行 {}：{e}", program.display()))?;
    Ok(HostOut {
        success: out.status.success(),
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

pub fn format_host_failure(host: &str, action: &str, out: &HostOut) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(out.stdout.trim())
        && let Some(msg) = v["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .filter(|s| !s.trim().is_empty())
    {
        return format!("{host} {action} 失败：{}", msg.trim());
    }
    let detail = if !out.stderr.trim().is_empty() {
        out.stderr.trim()
    } else if !out.stdout.trim().is_empty() {
        out.stdout.trim()
    } else {
        return format!("{host} {action} 失败（退出码 {}）", out.code);
    };
    format!("{host} {action} 失败：{detail}")
}
