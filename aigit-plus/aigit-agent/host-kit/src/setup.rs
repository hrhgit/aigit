//! Adapter side of the v1 batch setup protocol.

use crate::contract::{CONTRACT_VERSION, Host};
use crate::frame;
use aigit_plugin_kit::{fsutil, git, platform};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{self, BufRead};
use std::path::PathBuf;

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Plan,
    Install,
    Check,
    RemovePlan,
    Remove,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Project,
    Global,
}

#[derive(Deserialize)]
pub struct Request {
    version: u32,
    id: String,
    pub program: String,
    pub dirs: Vec<PathBuf>,
    #[serde(deserialize_with = "string_variant")]
    pub op: Op,
    #[serde(deserialize_with = "string_variant")]
    scope: Scope,
}

// v1 requires strings. Serde also accepts {"install":null} for a unit variant.
fn string_variant<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    use serde::de::IntoDeserializer;
    T::deserialize(String::deserialize(input)?.into_deserializer())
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

/// A host-specific action or manual step surfaced through the generic setup
/// report. The installer renders the message without a host-specific branch.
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

fn read_request(
    input: &mut impl BufRead,
    id: &str,
    label: &str,
    scopes: &[Scope],
) -> Result<Request, String> {
    let request: Request = frame::read_line(input, &format!("读取 {label} setup 请求"))?;
    if !input.fill_buf().map_err(|e| e.to_string())?.is_empty() {
        return Err("setup 只接受一行请求".into());
    }
    if request.version != CONTRACT_VERSION || request.id != id {
        return Err(format!("{label} setup 请求的宿主名或版本不匹配"));
    }
    if !scopes.contains(&request.scope) {
        return Err(match request.scope {
            Scope::Project => format!("{label} 只支持全局装卸，请使用 --global"),
            Scope::Global => format!("{label} 不支持全局装卸"),
        });
    }
    // Compare the exact invoked path, including any registration symlink.
    let program = platform::invoked_exe().map_err(|e| e.to_string())?;
    if !program.is_absolute() || program.to_str() != Some(&request.program) {
        return Err("program 必须是调用本宿主的绝对路径".into());
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let repo = git::discover_dirs(&cwd, false).map_err(|e| e.message)?;
    let mut seen = HashSet::new();
    for dir in &request.dirs {
        if !dir.is_absolute() || !dir.is_dir() || !seen.insert(fsutil::dir_key(dir)) {
            return Err(format!(
                "目录必须存在、为绝对路径且不重复：{}",
                dir.display()
            ));
        }
        let target = git::discover_dirs(dir, false).map_err(|e| e.message)?;
        if !fsutil::same_dir(&repo.common_dir, &target.common_dir)
            || !target
                .worktree
                .is_some_and(|root| fsutil::same_dir(&root, dir))
        {
            return Err(format!("目录不属于当前仓库的工作树根：{}", dir.display()));
        }
    }
    Ok(request)
}

/// Validate the whole batch before the adapter can inspect or modify native files.
/// The same scope declaration gates requests and accompanies successful replies.
pub fn run(
    host: &dyn Host,
    label: &str,
    scopes: &[Scope],
    execute: fn(&Request) -> Result<Report, String>,
) -> Result<i32, String> {
    let id = host.name();
    let result = read_request(&mut io::stdin().lock(), id, label, scopes)
        .and_then(|request| execute(&request));
    let code = i32::from(result.is_err());
    let response = match result {
        Ok(report) => {
            let wake = host.wake_capabilities();
            json!({
                "version": CONTRACT_VERSION, "id": id, "ok": true, "message": report.message,
                "items": report.items, "affects": report.affects, "scopes": scopes,
                "notices": report.notices,
                "wake": {"can_wake": wake.can_wake, "checks_idle": wake.checks_idle}
            })
        }
        Err(message) => json!({
            "version": CONTRACT_VERSION, "id": id, "ok": false, "message": message, "items": []
        }),
    };
    frame::send(&mut io::stdout().lock(), &response)?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_operations_and_scopes_require_strings() {
        let request = json!({
            "version": CONTRACT_VERSION, "id": "demo", "program": "/bin/demo",
            "dirs": [], "op": "install", "scope": "global"
        });
        let valid: Request = frame::decode(request.to_string().as_bytes()).unwrap();
        assert!(valid.writes() && valid.global());

        for field in ["op", "scope"] {
            let mut malformed = request.clone();
            let variant = request[field].as_str().unwrap();
            malformed[field] = json!({variant: null});
            assert!(frame::decode::<Request>(malformed.to_string().as_bytes()).is_err());
        }
    }
}
