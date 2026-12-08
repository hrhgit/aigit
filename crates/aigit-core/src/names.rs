//! Three-part names on versions and landings: owner, machine, and agent
//! (docs/core/names.md).
//!
//! Owner comes from the commit author; machine (`Aigit-Machine: <id> <name>`)
//! and agent (`Aigit-Agent: <vendor>/<session>`) live as trailers on the
//! version commit and are copied onto the landing commit.
use crate::error::{Result, err};
use crate::git::{Git, Ident, trailers};
use crate::store::{Store, one, row};
use crate::{hook, platform};
use rusqlite::Connection;
use serde_json::{Value, json};

pub const MACHINE_TRAILER: &str = "Aigit-Machine";
pub const AGENT_TRAILER: &str = "Aigit-Agent";
pub const AGENT_ENV: &str = "AIGIT_AGENT";
pub const MACHINE_NAME_KEY: &str = "aigit.machineName";
pub const MACHINE_META: &str = "machine";

/// The three-part name attached to a version, change, or landing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
    pub fn from_ident(ident: Ident) -> Who {
        Who {
            name: ident.name,
            email: ident.email,
            machine: None,
            machine_id: None,
            agent: None,
        }
    }

    pub fn ident(&self) -> Ident {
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

    pub fn from_json(v: &Value) -> Option<Who> {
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

    /// Validate an optional `who` object passed in a JSON request (e.g. `revert`).
    pub fn from_request(v: &Value) -> Result<Option<Who>> {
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

    pub fn display(&self) -> String {
        format_parts(&self.name, self.machine.as_deref(), self.agent.as_deref())
    }

    /// Append `Aigit-Machine` and `Aigit-Agent` trailer lines for this identity.
    pub fn push_trailers(&self, text: &mut String) {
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

/// Validate `AIGIT_AGENT` / `Aigit-Agent`: `<vendor>/<session>`, no line
/// breaks, `<vendor>` is a plain word (`hook::plain`), `<session>` non-empty.
pub fn check_agent(agent: &str) -> Result<()> {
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
    if !hook::plain(vendor) {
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
pub fn check_machine_name(raw: &str) -> Result<Option<String>> {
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
pub fn env_agent() -> Result<Option<String>> {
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

/// Complete a local `Stamp` using the center's machine id and hostname fallback.
pub fn resolve_stamp(
    store: &Store,
    configured_machine: Option<String>,
    agent: Option<String>,
) -> Result<Stamp> {
    let machine_id = store.machine_id()?;
    let machine = configured_machine
        .or_else(platform::hostname)
        .unwrap_or_else(|| machine_id.chars().take(8).collect());
    Ok(Stamp {
        machine_id,
        machine,
        agent,
    })
}

/// Resolve the full local three-part `Who` (owner, machine, agent).
pub fn local_who(store: &Store, git: &Git) -> Result<Who> {
    let (configured, agent) = validate_local(git)?;
    let stamp = resolve_stamp(store, configured, agent)?;
    let ident = git.ident();
    Ok(Who {
        name: ident.name,
        email: ident.email,
        machine: Some(stamp.machine),
        machine_id: Some(stamp.machine_id),
        agent: stamp.agent,
    })
}

/// Parse an `Aigit-Machine` trailer value (`<id> <name>`).
pub fn parse_machine(raw: &str) -> Result<(String, String)> {
    if raw.contains(['\n', '\r', '\0']) {
        return err(
            "bad_name",
            format!("Aigit-Machine 不能包含换行：{}", raw.escape_debug()),
        );
    }
    let Some((id, name)) = raw.split_once(' ') else {
        return err(
            "bad_name",
            format!(
                "Aigit-Machine 要写成 <机器编号> <机器名>：{}",
                raw.escape_debug()
            ),
        );
    };
    let name = name.trim();
    if id.is_empty() || id.chars().any(char::is_whitespace) || name.is_empty() {
        return err(
            "bad_name",
            format!(
                "Aigit-Machine 要写成 <机器编号> <机器名>：{}",
                raw.escape_debug()
            ),
        );
    }
    Ok((id.to_string(), name.to_string()))
}

/// Append `Aigit-Machine` and `Aigit-Agent` trailer lines to a commit message.
pub fn push_trailers(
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
pub fn from_commit_strict(author: &Ident, message: &str) -> Result<Who> {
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
pub fn from_commit(author: &Ident, message: &str) -> Who {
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
pub fn format_parts(name: &str, machine: Option<&str>, agent: Option<&str>) -> String {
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

type WhoRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn from_row((name, email, machine, machine_id, agent): WhoRow) -> Who {
    Who {
        name,
        email,
        machine,
        machine_id,
        agent,
    }
}

/// The `Who` of one recorded version.
pub(crate) fn version_who(db: &Connection, sha: &str) -> Result<Option<Who>> {
    let sql = "SELECT name, email, machine, machine_id, agent FROM versions WHERE commit_sha=?1";
    Ok(row::<WhoRow>(db, sql, [sha])?.map(from_row))
}

/// The `Who` of a change: its latest version's `Who`, falling back to
/// `changes.name` when no version row is present.
pub(crate) fn change_who(db: &Connection, change: &str) -> Result<Option<Who>> {
    let sql = "SELECT name, email, machine, machine_id, agent FROM versions
               WHERE change_id=?1 ORDER BY seq DESC LIMIT 1";
    if let Some(r) = row::<WhoRow>(db, sql, [change])? {
        return Ok(Some(from_row(r)));
    }
    let name: Option<String> = one(db, "SELECT name FROM changes WHERE id=?1", [change])?;
    Ok(name.map(|name| Who {
        name,
        ..Who::default()
    }))
}

pub(crate) type OptWhoRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// Build `Who` from joined optional columns (e.g. `LEFT JOIN versions`),
/// returning `None` when no name is present.
pub(crate) fn opt_who((name, email, machine, machine_id, agent): OptWhoRow) -> Option<Who> {
    Some(Who {
        name: name?,
        email: email.unwrap_or_default(),
        machine,
        machine_id,
        agent,
    })
}

/// Build a change's `Who` from an optional joined latest-version `Who`,
/// falling back to `changes.name` when no version row is present.
pub(crate) fn who_or_name(row: OptWhoRow, fallback_name: &str) -> Who {
    opt_who(row).unwrap_or_else(|| Who {
        name: fallback_name.to_string(),
        ..Who::default()
    })
}

/// The `Who` of a recorded landing (preferring what was read from the landing
/// commit on main, falling back to the version table for pre-migration rows).
///
/// Transitional compat: the `LEFT JOIN versions` / `COALESCE` fallback exists
/// only for `landings` rows written before 2026-12-08 (when `name..agent`
/// columns were added to `landings`). Remove together with `migrate.rs` when
/// `FORMAT` (`store.rs`) is next raised.
pub(crate) fn landing_who(db: &Connection, landing: &str) -> Result<Option<Who>> {
    let sql = "SELECT COALESCE(l.name, v.name), COALESCE(l.email, v.email),
                      COALESCE(l.machine, v.machine), COALESCE(l.machine_id, v.machine_id),
                      COALESCE(l.agent, v.agent)
               FROM landings l LEFT JOIN versions v ON v.commit_sha=l.version
               WHERE l.main_commit=?1";
    Ok(row::<OptWhoRow>(db, sql, [landing])?.and_then(opt_who))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_validation() {
        for good in [
            "claude/5f3a1234",
            "codex/thread-1",
            "agy/conv_2.0",
            "dsh/a/b",
            "9agent/x",
        ] {
            assert!(check_agent(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "claude",
            "/5f3a",
            "-claude/5f3a",
            ".claude/5f3a",
            "claude code/5f3a",
            "中文/5f3a",
            "claude/",
            "claude/  ",
            "claude/5f3a ",
            "claude/5f3a\nnext",
            "claude/5f3a\rnext",
        ] {
            let err = check_agent(bad).unwrap_err();
            assert_eq!(err.code, "bad_name", "{bad:?}");
        }
    }

    #[test]
    fn machine_name_validation() {
        assert_eq!(
            check_machine_name("laptop").unwrap(),
            Some("laptop".to_string())
        );
        assert_eq!(
            check_machine_name("alice's laptop").unwrap(),
            Some("alice's laptop".to_string())
        );
        assert_eq!(check_machine_name("").unwrap(), None);
        assert_eq!(check_machine_name("   ").unwrap(), None);
        for bad in ["foo\nbar", "foo\n", "foo\rbar", "\nfoo"] {
            assert_eq!(check_machine_name(bad).unwrap_err().code, "bad_name");
        }
    }

    #[test]
    fn machine_trailer_parsing() {
        assert_eq!(
            parse_machine("7f3c9a01 laptop").unwrap(),
            ("7f3c9a01".into(), "laptop".into())
        );
        assert_eq!(
            parse_machine("7f3c9a01 alice's big laptop").unwrap(),
            ("7f3c9a01".into(), "alice's big laptop".into())
        );
        for bad in ["", "onlyid", "id ", " name", "id\tfoo name"] {
            assert_eq!(parse_machine(bad).unwrap_err().code, "bad_name", "{bad:?}");
        }
    }

    #[test]
    fn human_formatting() {
        assert_eq!(
            format_parts("alice", Some("laptop"), Some("claude/5f3a9876")),
            "alice@laptop/claude#5f3a"
        );
        assert_eq!(format_parts("alice", Some("laptop"), None), "alice@laptop");
        assert_eq!(
            format_parts("alice", None, Some("claude/5f3a9876")),
            "alice/claude#5f3a"
        );
        assert_eq!(format_parts("alice", None, None), "alice");
        assert_eq!(
            format_parts("alice", Some("laptop"), Some("codex/ab")),
            "alice@laptop/codex#ab"
        );
    }

    #[test]
    fn trailers_round_trip() {
        let mut msg = "title\n\nAigit-Change: 0123456789abcdef\n".to_string();
        push_trailers(
            &mut msg,
            Some("7f3c9a01"),
            Some("my laptop"),
            Some("claude/5f3a9999"),
        );
        let author = Ident {
            name: "alice".into(),
            email: "alice@example.com".into(),
        };
        let who = from_commit_strict(&author, &msg).unwrap();
        assert_eq!(who.machine_id.as_deref(), Some("7f3c9a01"));
        assert_eq!(who.machine.as_deref(), Some("my laptop"));
        assert_eq!(who.agent.as_deref(), Some("claude/5f3a9999"));
        assert_eq!(who.display(), "alice@my laptop/claude#5f3a");
    }

    #[test]
    fn from_request_rejects_half_filled_machine() {
        let only_name = json!({"name": "alice", "email": "a@b", "machine": "laptop"});
        assert_eq!(Who::from_request(&only_name).unwrap_err().code, "bad_name");
        let only_id = json!({"name": "alice", "email": "a@b", "machine_id": "7f3c9a01"});
        assert_eq!(Who::from_request(&only_id).unwrap_err().code, "bad_name");
        let blank_name = json!({"name": "alice", "machine": "   ", "machine_id": "7f3c9a01"});
        assert_eq!(Who::from_request(&blank_name).unwrap_err().code, "bad_name");
        let both = json!({"name": "alice", "machine": "laptop", "machine_id": "7f3c9a01"});
        let ok = Who::from_request(&both).unwrap().unwrap();
        assert_eq!(ok.machine.as_deref(), Some("laptop"));
        assert_eq!(ok.machine_id.as_deref(), Some("7f3c9a01"));
        let neither = json!({"name": "alice"});
        let ok = Who::from_request(&neither).unwrap().unwrap();
        assert_eq!(ok.machine, None);
        assert_eq!(ok.machine_id, None);
    }
}
