//! Resolve human-facing machine and session names to exact message targets.

use crate::store;
use aigit_max_kit::{AgentSession, Directory, split_address};
use aigit_plugin_kit::{Error, Result, aigit, err, git::Git};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub machine: String,
    pub to_agent: Option<String>,
    pub to_session: Option<String>,
}

/// 版本化的收件地址，参与消息去重和收件确认。旧收件机也会按指定地址处理，
/// 不会当成发给所有活跃会话的消息。
pub const NEW_SESSION: &str = "@new:v1";

impl Resolved {
    pub fn with_session_default(mut self) -> Result<Self> {
        let session = self.to_session.as_deref().or_else(|| {
            self.to_agent
                .as_deref()
                .and_then(|address| split_address(address).1)
        });
        if session == Some(NEW_SESSION) {
            return err("argument", "@new:v1 是新会话的保留地址，请省略会话号");
        }
        if session.is_none() {
            self.to_session = Some(NEW_SESSION.into());
        }
        Ok(self)
    }
}

/// 只用收件机自己公布的记录，其他机器留存的副本可能已经过期。
pub fn receiver_default(git: &Git, start: &Path, machine: &str) -> Result<String> {
    if let Some(oid) = message_oid(start, machine)?
        && let Some(snapshot) = store::published(git, &oid)?
            .directory()
            .default_agents
            .remove(machine)
        && let Some(agent) = snapshot.agent
    {
        return Ok(agent);
    }
    err(
        "to_agent_required",
        format!("收件机器 {machine} 未公布默认 Agent，请填写 --to-agent 类型"),
    )
}

pub fn resolve(
    start: &Path,
    state: &Directory,
    destination: &str,
    session_query: Option<&str>,
    to_agent: Option<&str>,
    receiver_default: impl FnOnce(&str) -> Result<String>,
) -> Result<Resolved> {
    let destination = destination.trim();
    if destination.is_empty() {
        return Err(Error::new("argument", "收件机器或会话标题不能为空"));
    }

    if let Some(machine) = find_machine(start, destination)? {
        let default_agent;
        let agent = match to_agent {
            Some(agent) => agent,
            None => {
                default_agent = receiver_default(&machine)?;
                &default_agent
            }
        };
        return resolve_known_machine(
            state,
            machine,
            session_query,
            Some(agent),
            is_machine_id(destination),
        );
    }
    if session_query.is_some() {
        return Err(unknown_machine(destination));
    }

    let target = resolve_global_title(state, destination, to_agent)?;
    if to_agent.is_none() && target.to_agent.as_ref() != Some(&receiver_default(&target.machine)?) {
        return err(
            "to_agent_required",
            "会话所属 Agent 与收件机默认值不同，请明确填写 --to-agent 类型",
        );
    }
    Ok(target)
}

/// 查询和发送共用同一份机器目录。只有发送时可以把未命中的名称当作会话标题。
pub fn find_machine(start: &Path, destination: &str) -> Result<Option<String>> {
    if is_machine_id(destination) {
        return Ok(Some(destination.to_owned()));
    }
    let machines = machine_list(start)?;
    let named: Vec<_> = machines
        .iter()
        .filter(|machine| machine.name == destination)
        .collect();
    if named.len() > 1 {
        return Err(Error::new(
            "ambiguous_target",
            format!(
                "机器名 {destination} 对应多个机器：{}；请改用完整机器号",
                named
                    .iter()
                    .map(|machine| format!("{} ({})", machine.name, machine.id))
                    .collect::<Vec<_>>()
                    .join("、")
            ),
        ));
    }
    Ok(named.first().map(|machine| machine.id.clone()))
}

pub fn unknown_machine(destination: &str) -> Error {
    Error::new(
        "target_not_found",
        format!("没有找到机器名 {destination}，请先运行 aigit multi status --json 查看机器名"),
    )
}

pub fn is_machine_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn machine_entries(start: &Path) -> Result<Vec<serde_json::Value>> {
    let (_, mut status) = aigit::json(start, &["multi", "status", "--json"]).ok_or_else(|| {
        Error::new(
            "target_lookup",
            "无法读取机器列表，请先运行 aigit multi status --json",
        )
    })?;
    let serde_json::Value::Array(entries) = status["machines"].take() else {
        return Err(Error::new(
            "target_lookup",
            "机器列表格式无效，请先运行 aigit multi status --json",
        ));
    };
    Ok(entries)
}

pub fn message_oid(start: &Path, id: &str) -> Result<Option<String>> {
    let Some(entry) = machine_entries(start)?
        .into_iter()
        .find(|row| row["machine"] == id)
    else {
        return Ok(None);
    };
    let oid = entry["fact_oids"]["message"].as_str();
    if oid.is_none()
        && entry["facts"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == "message"))
    {
        return Err(Error::new(
            "protocol",
            "本机 aigit-multi 未提供消息对象号，请与 aigit-message 一起更新",
        ));
    }
    Ok(oid.map(str::to_owned))
}

fn machine_list(start: &Path) -> Result<Vec<Machine>> {
    let machines = machine_entries(start)?
        .iter()
        .filter_map(|entry| {
            Some(Machine {
                id: entry["machine"].as_str()?.to_owned(),
                name: entry["name"].as_str()?.trim().to_owned(),
            })
        })
        .filter(|machine| !machine.id.is_empty() && !machine.name.is_empty())
        .collect();
    Ok(machines)
}

fn resolve_known_machine(
    state: &Directory,
    machine: String,
    session_query: Option<&str>,
    to_agent: Option<&str>,
    allow_unknown_session: bool,
) -> Result<Resolved> {
    let Some(query) = session_query
        .map(str::trim)
        .filter(|query| !query.is_empty())
    else {
        return Ok(Resolved {
            machine,
            to_agent: to_agent.map(str::to_owned),
            to_session: None,
        });
    };

    let address = to_agent.map(split_address);
    let host = address.map(|(host, _)| host);
    let exact_session = address.and_then(|(_, session)| session);
    let sessions = state
        .sessions
        .get(&machine)
        .map(|snapshot| snapshot.sessions.as_slice())
        .unwrap_or(&[]);
    if let Some(session) = exact_session
        && session != query
    {
        return Err(Error::new(
            "argument",
            "--to-agent 已包含会话号，不能再用不同的 --to-session",
        ));
    }

    let session_ids: Vec<_> = sessions
        .iter()
        .filter(|entry| host.is_none_or(|wanted| entry.agent == wanted))
        .filter(|entry| exact_session.is_none_or(|wanted| entry.session == wanted))
        .filter(|entry| entry.session == query)
        .collect();
    if !session_ids.is_empty() {
        return Ok(Resolved {
            machine,
            to_agent: to_agent.map(str::to_owned),
            to_session: Some(query.to_owned()),
        });
    }

    let title_matches: Vec<_> = sessions
        .iter()
        .filter(|entry| host.is_none_or(|wanted| entry.agent == wanted))
        .filter(|entry| exact_session.is_none_or(|wanted| entry.session == wanted))
        .filter(|entry| {
            entry
                .title
                .as_deref()
                .is_some_and(|title| title.eq_ignore_ascii_case(query))
        })
        .collect();
    match title_matches.as_slice() {
        [entry] => Ok(Resolved {
            machine,
            to_agent: Some(entry.agent.clone()),
            to_session: Some(entry.session.clone()),
        }),
        [] if allow_unknown_session
            && !sessions.iter().any(|entry| {
                entry.session == query
                    || entry
                        .title
                        .as_deref()
                        .is_some_and(|title| title.eq_ignore_ascii_case(query))
            }) =>
        {
            Ok(Resolved {
                machine,
                to_agent: to_agent.map(str::to_owned),
                to_session: Some(query.to_owned()),
            })
        }
        [] => Err(Error::new(
            "target_not_found",
            format!(
                "机器 {machine} 上没有找到会话号或标题 {query}，请先运行 aigit message sessions --machine {machine}"
            ),
        )),
        _ => Err(ambiguous_sessions(query, &machine, &title_matches)),
    }
}

fn resolve_global_title(
    state: &Directory,
    title: &str,
    to_agent: Option<&str>,
) -> Result<Resolved> {
    let address = to_agent.map(split_address);
    let host = address.map(|(host, _)| host);
    let exact_session = address.and_then(|(_, session)| session);
    let mut matches = Vec::new();
    for (machine, snapshot) in &state.sessions {
        for session in &snapshot.sessions {
            if host.is_some_and(|wanted| wanted != session.agent)
                || exact_session.is_some_and(|wanted| wanted != session.session)
                || !session
                    .title
                    .as_deref()
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(title))
            {
                continue;
            }
            matches.push((machine, session));
        }
    }
    match matches.as_slice() {
        [(machine, session)] => Ok(Resolved {
            machine: (*machine).clone(),
            to_agent: Some(session.agent.clone()),
            to_session: Some(session.session.clone()),
        }),
        [] => Err(Error::new(
            "target_not_found",
            format!("没有找到会话标题 {title}，请先运行 aigit message sessions --search {title}"),
        )),
        _ => {
            let candidates = matches
                .iter()
                .map(|(machine, session)| candidate_label(machine, session))
                .collect::<Vec<_>>()
                .join("、");
            Err(Error::new(
                "ambiguous_target",
                format!(
                    "会话标题 {title} 对应多个会话：{candidates}；请使用机器名和 --to-session 会话号，必要时加 --to-agent 类型"
                ),
            ))
        }
    }
}

fn ambiguous_sessions(query: &str, machine: &str, sessions: &[&AgentSession]) -> Error {
    let candidates = sessions
        .iter()
        .map(|session| format!("{}/{}", session.agent, session.session))
        .collect::<Vec<_>>()
        .join("、");
    Error::new(
        "ambiguous_target",
        format!(
            "机器 {machine} 上的会话标题 {query} 对应多个会话：{candidates}；请加 --to-agent 类型或改用会话号"
        ),
    )
}

fn candidate_label(machine: &str, session: &AgentSession) -> String {
    format!("{machine}: {}/{}", session.agent, session.session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_max_kit::SessionSnapshot;

    fn state() -> Directory {
        let mut state = Directory::default();
        state.sessions.insert(
            "machine-a".into(),
            SessionSnapshot {
                seen_at: 1,
                sessions: vec![AgentSession {
                    agent: "codex".into(),
                    session: "session-a".into(),
                    dir: "/work/a".into(),
                    idle_since: None,
                    title: Some("Remote test".into()),
                }],
            },
        );
        state
    }

    #[test]
    fn exact_machine_and_session_ids_are_preserved() {
        let resolved = resolve_known_machine(
            &state(),
            "machine-a".into(),
            Some("session-a"),
            Some("codex"),
            false,
        )
        .unwrap();
        assert_eq!(resolved.machine, "machine-a");
        assert_eq!(resolved.to_agent.as_deref(), Some("codex"));
        assert_eq!(resolved.to_session.as_deref(), Some("session-a"));
    }

    #[test]
    fn exact_address_works_without_a_directory() {
        let machine = "1234567890abcdef1234567890abcdef";
        let resolved = resolve(
            Path::new("."),
            &Directory::default(),
            machine,
            Some("session-a"),
            Some("codex"),
            |_| panic!("explicit addresses do not need a default"),
        )
        .unwrap();
        assert_eq!(resolved.machine, machine);
        assert_eq!(resolved.to_agent.as_deref(), Some("codex"));
        assert_eq!(resolved.to_session.as_deref(), Some("session-a"));
    }

    #[test]
    fn title_resolves_to_exact_session() {
        let resolved = resolve_known_machine(
            &state(),
            "machine-a".into(),
            Some("remote test"),
            None,
            false,
        )
        .unwrap();
        assert_eq!(resolved.to_agent.as_deref(), Some("codex"));
        assert_eq!(resolved.to_session.as_deref(), Some("session-a"));
    }

    #[test]
    fn global_title_requires_a_unique_match() {
        let resolved = resolve_global_title(&state(), "REMOTE TEST", None).unwrap();
        assert_eq!(resolved.machine, "machine-a");
        assert_eq!(resolved.to_session.as_deref(), Some("session-a"));
    }

    #[test]
    fn duplicate_global_title_lists_candidates() {
        let mut state = state();
        state.sessions.insert(
            "machine-b".into(),
            SessionSnapshot {
                seen_at: 2,
                sessions: vec![AgentSession {
                    agent: "claude".into(),
                    session: "session-b".into(),
                    dir: "/work/b".into(),
                    idle_since: None,
                    title: Some("Remote test".into()),
                }],
            },
        );
        let error = resolve_global_title(&state, "Remote test", None).unwrap_err();
        assert_eq!(error.code, "ambiguous_target");
        assert!(error.message.contains("machine-a: codex/session-a"));
        assert!(error.message.contains("machine-b: claude/session-b"));
    }

    #[test]
    fn missing_named_session_is_explicit() {
        let error = resolve_known_machine(
            &state(),
            "machine-a".into(),
            Some("missing title"),
            None,
            false,
        )
        .unwrap_err();
        assert_eq!(error.code, "target_not_found");
        assert!(error.message.contains("missing title"));
    }
}
