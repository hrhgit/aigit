//! Three-part names on versions and landings: owner, machine, and agent
//! (docs/core/names.md).
//!
//! Owner comes from the commit author; machine (`Aigit-Machine: <id> <name>`)
//! and agent (`Aigit-Agent: <vendor>/<session>`) live as trailers on the
//! version commit and are copied onto the landing commit.
#[cfg(not(feature = "native-store"))]
mod db;
#[cfg(feature = "native-store")]
mod native_db;
#[cfg(test)]
mod tests;

#[cfg(not(feature = "native-store"))]
pub(crate) use db::{change_who, landing_who, opt_who, version_who, who_or_name};
#[cfg(feature = "native-store")]
pub(crate) use native_db::{change_who, landing_who, opt_who, version_who, who_or_name};

use crate::error::{Result, err};
use crate::git::{Git, Ident, trailers};
use crate::message::trailers as key;
use crate::platform;
use crate::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(crate) const MACHINE_TRAILER: &str = key::MACHINE;
pub(crate) const AGENT_TRAILER: &str = key::AGENT;
pub(crate) const AGENT_ENV: &str = "AIGIT_AGENT";
pub(crate) const MACHINE_NAME_KEY: &str = "aigit.machineName";
pub(crate) const MACHINE_META: &str = "machine";

/// The three-part name attached to a version, change, or landing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Who {
    pub name: String,
    pub email: String,
    pub machine: Option<String>,
    pub machine_id: Option<String>,
    pub agent: Option<String>,
}

/// The machine and agent parts recorded on a commit made on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub machine_id: String,
    pub machine: String,
    pub agent: Option<String>,
}

impl Who {
    pub(crate) fn from_ident(ident: Ident) -> Who {
        Who {
            name: ident.name,
            email: ident.email,
            machine: None,
            machine_id: None,
            agent: None,
        }
    }

    pub(crate) fn ident(&self) -> Ident {
        Ident {
            name: self.name.clone(),
            email: self.email.clone(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "email": self.email,
            "machine": self.machine,
            "machine_id": self.machine_id,
            "agent": self.agent,
        })
    }

    pub(crate) fn from_json(v: &Value) -> Option<Who> {
        let obj = v.as_object()?;
        Some(Who {
            name: obj.get("name")?.as_str()?.to_string(),
            email: obj
                .get("email")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            machine: obj
                .get("machine")
                .and_then(Value::as_str)
                .map(str::to_string),
            machine_id: obj
                .get("machine_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            agent: obj.get("agent").and_then(Value::as_str).map(str::to_string),
        })
    }

    /// Validate an optional `who` object passed in a JSON request (e.g. `enqueue` revert/rollback, `advance`).
    pub(crate) fn from_request(v: &Value) -> Result<Option<Who>> {
        if v.is_null() {
            return Ok(None);
        }
        let Some(obj) = v.as_object() else {
            return err("usage", "请求的 who 要是一个 JSON 对象");
        };
        let opt_str = |k: &str| -> Result<Option<&str>> {
            match obj.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.as_str())),
                Some(_) => err("usage", format!("请求的 who.{k} 要是字符串")),
            }
        };
        let Some(name) = opt_str("name")?.filter(|s| !s.trim().is_empty()) else {
            return err("usage", "请求的 who.name 要是非空字符串");
        };
        if name.contains(['\n', '\r', '\0']) {
            return err(
                "bad_name",
                format!("who.name 不能包含换行：{}", name.escape_debug()),
            );
        }
        let email = opt_str("email")?.unwrap_or("");
        if email.contains(['\n', '\r', '\0']) {
            return err(
                "bad_name",
                format!("who.email 不能包含换行：{}", email.escape_debug()),
            );
        }
        let machine = match opt_str("machine")? {
            Some(raw) => check_machine_name(raw)?,
            None => None,
        };
        let machine_id = match opt_str("machine_id")? {
            Some("") | None => None,
            Some(raw) => {
                if raw.contains(['\n', '\r', '\0']) || raw.chars().any(char::is_whitespace) {
                    return err(
                        "bad_name",
                        format!("who.machine_id 不能包含空白或换行：{}", raw.escape_debug()),
                    );
                }
                Some(raw.to_string())
            }
        };
        if machine.is_some() != machine_id.is_some() {
            return err(
                "bad_name",
                "请求的 who.machine 和 who.machine_id 要同时提供或同时省略",
            );
        }
        let agent = match opt_str("agent")? {
            Some("") | None => None,
            Some(raw) => {
                check_agent(raw)?;
                Some(raw.to_string())
            }
        };
        Ok(Some(Who {
            name: name.to_string(),
            email: email.to_string(),
            machine,
            machine_id,
            agent,
        }))
    }

    #[cfg(test)]
    fn display(&self) -> String {
        format_parts(&self.name, self.machine.as_deref(), self.agent.as_deref())
    }

    /// Append `Aigit-Machine` and `Aigit-Agent` trailer lines for this identity.
    pub(crate) fn push_trailers(&self, text: &mut String) {
        push_trailers(
            text,
            self.machine_id.as_deref(),
            self.machine.as_deref(),
            self.agent.as_deref(),
        );
    }
}

impl Stamp {
    /// Append `Aigit-Machine` and `Aigit-Agent` trailer lines for this stamp.
    pub fn push_trailers(&self, text: &mut String) {
        push_trailers(
            text,
            Some(&self.machine_id),
            Some(&self.machine),
            self.agent.as_deref(),
        );
    }
}

/// A plain identifier word used for plugin names, hold keys, and agent vendors:
/// ASCII letters, digits, `-`, `_`, `.`, starting with an ASCII letter or digit.
pub fn plain(name: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    name.starts_with(|c: char| c.is_ascii_alphanumeric()) && name.chars().all(part)
}

/// Single invalid-name message shared by plugins, hooks, and holds.
pub fn bad_name_message(label: &str, name: &str) -> String {
    let shown = name.escape_debug();
    format!("{label} {shown} 不能用：只能是字母、数字和 - _ .，以字母或数字开头")
}

/// Validate a plain identifier (`plain(name)`), returning a `usage` error on failure.
pub fn check_plain(label: &str, name: &str) -> Result<()> {
    if plain(name) {
        return Ok(());
    }
    err("usage", bad_name_message(label, name))
}

/// Validate `AIGIT_AGENT` / `Aigit-Agent`: `<vendor>/<session>`, no line
/// breaks, `<vendor>` is a plain word (`plain`), `<session>` non-empty.
pub(crate) fn check_agent(agent: &str) -> Result<()> {
    if agent.contains(['\n', '\r', '\0']) {
        return err(
            "bad_name",
            format!("AIGIT_AGENT 不能包含换行：{}", agent.escape_debug()),
        );
    }
    let Some((vendor, session)) = agent.split_once('/') else {
        return err(
            "bad_name",
            format!("AIGIT_AGENT 要写成 <家>/<会话号>：{}", agent.escape_debug()),
        );
    };
    if !plain(vendor) {
        return err(
            "bad_name",
            format!(
                "AIGIT_AGENT 的家（/ 前面）要是一个普通的词（字母、数字和 - _ .，以字母或数字开头）：{}",
                agent.escape_debug()
            ),
        );
    }
    if session.trim().is_empty() || session != session.trim() {
        return err(
            "bad_name",
            format!(
                "AIGIT_AGENT 的会话号（/ 后面）不能为空或带首尾空白：{}",
                agent.escape_debug()
            ),
        );
    }
    Ok(())
}

/// Validate `aigit.machineName`. Empty or whitespace-only means unset.
pub(crate) fn check_machine_name(raw: &str) -> Result<Option<String>> {
    if raw.contains(['\n', '\r', '\0']) {
        return err(
            "bad_name",
            format!("aigit.machineName 不能包含换行：{}", raw.escape_debug()),
        );
    }
    let trimmed = raw.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

/// Read and validate `AIGIT_AGENT` from the environment. Unset or empty -> `None`.
pub(crate) fn env_agent() -> Result<Option<String>> {
    let Ok(val) = std::env::var(AGENT_ENV) else {
        return Ok(None);
    };
    if val.is_empty() {
        return Ok(None);
    }
    check_agent(&val)?;
    Ok(Some(val))
}

/// Validate local `aigit.machineName` and `AIGIT_AGENT` without writing to the
/// database. Returns `(configured_machine_name, agent)`.
pub fn validate_local(git: &Git) -> Result<(Option<String>, Option<String>)> {
    let machine = match git.config_raw(MACHINE_NAME_KEY)? {
        Some(raw) => check_machine_name(&raw)?,
        None => None,
    };
    let agent = env_agent()?;
    Ok((machine, agent))
}

/// Generate a random 128-bit lowercase hex identifier (32 hex chars).
pub fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| crate::error::Error::new("io", format!("无法生成随机编号：{e}")))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Parse one `key=value` label line (shared by `Aigit-Label` trailers and
/// CLI `--label`): must be single-line without NUL, contain `=`, and have a
/// non-empty trimmed key.
pub fn parse_label(raw: &str) -> Option<(&str, &str)> {
    if raw.contains(['\n', '\r', '\0']) {
        return None;
    }
    let (k, v) = raw.split_once('=')?;
    let (k, v) = (k.trim(), v.trim());
    (!k.is_empty()).then_some((k, v))
}

/// Complete a local `Stamp` using the center's machine id and hostname fallback.
pub fn resolve_stamp(
    machine_id: String,
    configured_machine: Option<String>,
    agent: Option<String>,
) -> Stamp {
    let machine = configured_machine
        .or_else(platform::hostname)
        .unwrap_or_else(|| machine_id.chars().take(8).collect());
    Stamp {
        machine_id,
        machine,
        agent,
    }
}

/// Resolve the full local three-part `Who` (owner, machine, agent).
pub fn local_who(machine_id: String, git: &Git) -> Result<Who> {
    let (configured, agent) = validate_local(git)?;
    let stamp = resolve_stamp(machine_id, configured, agent);
    let ident = git.ident();
    Ok(Who {
        name: ident.name,
        email: ident.email,
        machine: Some(stamp.machine),
        machine_id: Some(stamp.machine_id),
        agent: stamp.agent,
    })
}

/// Kernel-internal helper resolving the local three-part `Who` from a `Store`.
pub(crate) fn store_local_who(store: &Store) -> Result<Who> {
    local_who(store.machine_id()?, &store.git)
}

/// Parse an `Aigit-Machine` trailer value (`<id> <name>`).
pub(crate) fn parse_machine(raw: &str) -> Result<(String, String)> {
    if raw.contains(['\n', '\r', '\0']) {
        return err(
            "bad_name",
            format!("Aigit-Machine 不能包含换行：{}", raw.escape_debug()),
        );
    }
    let bad = || {
        err(
            "bad_name",
            format!(
                "Aigit-Machine 要写成 <机器编号> <机器名>：{}",
                raw.escape_debug()
            ),
        )
    };
    let Some((id, name)) = raw.split_once(' ') else {
        return bad();
    };
    let name = name.trim();
    if id.is_empty() || id.chars().any(char::is_whitespace) || name.is_empty() {
        return bad();
    }
    Ok((id.to_string(), name.to_string()))
}

/// Append `Aigit-Machine` and `Aigit-Agent` trailer lines to a commit message.
pub(crate) fn push_trailers(
    text: &mut String,
    machine_id: Option<&str>,
    machine: Option<&str>,
    agent: Option<&str>,
) {
    if let (Some(id), Some(name)) = (machine_id, machine) {
        text.push_str(&format!("{MACHINE_TRAILER}: {id} {name}\n"));
    }
    if let Some(agent) = agent {
        text.push_str(&format!("{AGENT_TRAILER}: {agent}\n"));
    }
}

/// Read `Who` from a commit's author and trailers, rejecting malformed trailers
/// with `bad_name`. Missing trailers yield `None` (early versions).
pub(crate) fn from_commit_strict(author: &Ident, message: &str) -> Result<Who> {
    let (machine_id, machine) = match trailers(message, MACHINE_TRAILER).pop() {
        Some(raw) => {
            let (id, name) = parse_machine(&raw)?;
            (Some(id), Some(name))
        }
        None => (None, None),
    };
    let agent = match trailers(message, AGENT_TRAILER).pop() {
        Some(raw) => {
            check_agent(&raw)?;
            Some(raw)
        }
        None => None,
    };
    Ok(Who {
        name: author.name.clone(),
        email: author.email.clone(),
        machine,
        machine_id,
        agent,
    })
}

/// Read `Who` from a commit on main leniently: missing or malformed trailers
/// become `None` so reading main never fails.
pub(crate) fn from_commit(author: &Ident, message: &str) -> Who {
    let (machine_id, machine) = trailers(message, MACHINE_TRAILER)
        .pop()
        .and_then(|raw| parse_machine(&raw).ok())
        .map_or((None, None), |(id, name)| (Some(id), Some(name)));
    let agent = trailers(message, AGENT_TRAILER)
        .pop()
        .filter(|raw| check_agent(raw).is_ok());
    Who {
        name: author.name.clone(),
        email: author.email.clone(),
        machine,
        machine_id,
        agent,
    }
}

/// Human-readable form: `alice@laptop/claude#5f3a` (session truncated to 4
/// chars), `alice@laptop` when agent is absent, `alice` when both are absent.
pub(crate) fn format_parts(name: &str, machine: Option<&str>, agent: Option<&str>) -> String {
    let mut out = name.to_string();
    if let Some(m) = machine.filter(|m| !m.is_empty()) {
        out.push('@');
        out.push_str(m);
    }
    if let Some(a) = agent.filter(|a| !a.is_empty()) {
        out.push('/');
        if let Some((vendor, session)) = a.split_once('/') {
            let short: String = session.chars().take(4).collect();
            out.push_str(vendor);
            out.push('#');
            out.push_str(&short);
        } else {
            out.push_str(a);
        }
    }
    out
}

/// Format a JSON `who` object for human display, falling back to `fallback_name`.
pub fn format_who(who: &Value, fallback_name: &str) -> String {
    let Some(obj) = who.as_object() else {
        return fallback_name.to_string();
    };
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(fallback_name);
    let machine = obj.get("machine").and_then(Value::as_str);
    let agent = obj.get("agent").and_then(Value::as_str);
    format_parts(name, machine, agent)
}
