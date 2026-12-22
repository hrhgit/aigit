//! 跨机器消息插件。
mod provider;
mod store;

use aigit_max_kit::{AgentSession, MessageState, split_address};
use aigit_plugin_kit::aigit::{TellAction, TellOutcome, TellReq, TellTarget, send_tell};
use aigit_plugin_kit::{Global, Result, err, git::Git, now};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::Path;

const FACT_KEY: &str = "aigit-multi.fact.message";

#[derive(Parser)]
#[command(name = "aigit-message", version, about = "跨机器发送智能体消息")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 启用或停用跨机器消息
    Setup {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, conflicts_with = "dry_run")]
        remove: bool,
    },
    /// 给机器、某类 Agent 或指定会话发送消息
    Send {
        to_machine: String,
        body: String,
        /// Agent 类型，或完整的 Agent/会话号。
        #[arg(long)]
        to_agent: Option<String>,
        /// 精确的会话号，可与 --to-agent 组合。
        #[arg(long)]
        to_session: Option<String>,
        #[arg(long)]
        from_agent: Option<String>,
    },
    /// 查看收件箱，交给本机匹配的会话
    Inbox {
        #[arg(long)]
        agent: Option<String>,
    },
    /// 列出或搜索各机器最近上报的会话。
    Sessions {
        #[arg(long)]
        machine: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        search: Option<String>,
    },
    #[command(hide = true)]
    MultiFacts,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["multi-facts"]);
    if let Err(error) = dispatch(&cli) {
        cli.global.fail("aigit-message", &error, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let start = cli.global.start()?;
    if matches!(cli.command, Command::MultiFacts) {
        let request = serde_json::from_reader(std::io::stdin().lock())?;
        let response = provider::receive(&start, request)?;
        println!("{response}");
        return Ok(());
    }
    let git = Git::discover(Path::new(&start), false)?;
    match &cli.command {
        Command::Setup { dry_run, remove } => setup(cli, &git, *dry_run, *remove),
        Command::Send {
            to_machine,
            body,
            to_agent,
            to_session,
            from_agent,
        } => send(
            cli,
            &git,
            to_machine,
            body,
            to_agent.as_deref(),
            to_session.as_deref(),
            from_agent.as_deref(),
        ),
        Command::Inbox { agent } => inbox(cli, &git, agent.as_deref()),
        Command::Sessions {
            machine,
            agent,
            search,
        } => sessions(
            cli,
            &git,
            machine.as_deref(),
            agent.as_deref(),
            search.as_deref(),
        ),
        Command::MultiFacts => unreachable!(),
    }
}

fn setup(cli: &Cli, git: &Git, dry_run: bool, remove: bool) -> Result<()> {
    let wanted = if remove { "off" } else { "v1:both" };
    if !remove && git.config("aigit-multi.remote")?.is_none() {
        return err("config", "请先运行 aigit multi install 接入多机远端");
    }
    if !remove && !git.config_bool("aigit-multi.versions", true)? {
        return err(
            "config",
            "当前只共享主干，请先运行 aigit multi install --no-drafts",
        );
    }
    if !remove && !dry_run {
        store::read(git)?;
    }
    let current = git.config(FACT_KEY)?;
    let changed = current.as_deref().unwrap_or("off") != wanted;
    if changed && !dry_run {
        git.set_local_config(FACT_KEY, wanted)?;
    }
    if !remove && !dry_run {
        let start = cli.global.start()?;
        refresh_local_sessions(git, &start, &machine_id(&start)?)?;
    }
    let report = json!({"ok":true,"changed":changed,"enabled":!remove,"dry_run":dry_run});
    let text = match (dry_run, remove) {
        (true, false) => "将启用消息同步",
        (false, false) => "已启用消息同步",
        (true, true) => "将停用消息同步",
        (false, true) => "已停用消息同步",
    };
    cli.global.say(report, text);
    Ok(())
}

fn machine_id(start: &Path) -> Result<String> {
    let (_, status) = aigit_plugin_kit::aigit::json(start, &["status", "--no-plugins", "--json"])
        .ok_or_else(|| aigit_plugin_kit::Error::new("aigit", "无法读取本机机器号"))?;
    status["machine"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| aigit_plugin_kit::Error::new("aigit", "aigit status 未返回机器号"))
}

fn sync_once(start: &Path) -> std::result::Result<(), String> {
    let output = aigit_plugin_kit::aigit::run(start, &["multi", "run", "--once", "--json"], None)
        .ok_or_else(|| "无法启动 aigit multi".to_string())?;
    let response: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    if output.status.success() && response["ok"] == true {
        Ok(())
    } else {
        let code = response["error"].as_str().unwrap_or("sync");
        let message = response["message"].as_str().unwrap_or("同步未完成");
        Err(format!("{code}: {message}"))
    }
}

fn send(
    cli: &Cli,
    git: &Git,
    to_machine: &str,
    body: &str,
    to_agent: Option<&str>,
    to_session: Option<&str>,
    from_agent: Option<&str>,
) -> Result<()> {
    let start = cli.global.start()?;
    let local_machine = machine_id(&start)?;
    if to_machine.len() != 32 || !to_machine.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return err("argument", "收件机器需要完整的 32 位机器号");
    }
    let from_agent = from_agent
        .map(str::to_string)
        .or_else(|| std::env::var("AIGIT_AGENT").ok());
    if let Some(agent) = to_agent {
        let (host, id) = split_address(agent);
        if host.is_empty() || id == Some("") || (id.is_some() && to_session.is_some()) {
            return err(
                "argument",
                "请使用 --to-agent 类型 --to-session 会话号，或 --to-agent 类型/会话号",
            );
        }
    }
    if to_session == Some("") {
        return err("argument", "收件会话号不能为空");
    }
    let sessions = current_sessions(&start);
    let sent = store::update(git, &mut |state| {
        state.set_sessions(local_machine.clone(), sessions.clone(), now());
        Ok(state.send(
            &local_machine,
            from_agent.clone(),
            to_machine.to_string(),
            to_agent.map(str::to_string),
            to_session.map(str::to_string),
            body.to_string(),
        ))
    })?;
    let sync_after = sync_once(&start).err();
    let report = json!({"ok":true,"message":sent,"sync_after":sync_after.clone()});
    let text = sync_after.map_or_else(
        || format!("已发送消息 {}", sent.id),
        |error| format!("消息 {} 已保存在本机，尚未同步：{error}", sent.id),
    );
    cli.global.say(report, text);
    Ok(())
}

fn inbox(cli: &Cli, git: &Git, agent: Option<&str>) -> Result<()> {
    let start = cli.global.start()?;
    let local_machine = machine_id(&start)?;
    refresh_local_sessions(git, &start, &local_machine)?;
    let sync_error = sync_once(&start).err();
    let env_agent = std::env::var("AIGIT_AGENT").ok();
    let current_agent = agent.or(env_agent.as_deref());
    let state: MessageState = store::read(git)?;
    let messages = state.inbox(&local_machine, current_agent);
    let deliveries = deliver_messages(&start, &messages, current_agent);
    let report = json!({"ok":true,"messages":messages,"deliveries":deliveries,"fresh":sync_error.is_none(),"sync_error":sync_error.clone()});
    let mut text = format!("收件箱有 {} 条消息", messages.len());
    if let Some(error) = sync_error {
        text.push_str(&format!("，当前结果可能不是最新的：{error}"));
    }
    cli.global.say(report, text);
    Ok(())
}

fn sessions(
    cli: &Cli,
    git: &Git,
    machine: Option<&str>,
    agent: Option<&str>,
    search: Option<&str>,
) -> Result<()> {
    let start = cli.global.start()?;
    let local_machine = machine_id(&start)?;
    refresh_local_sessions(git, &start, &local_machine)?;
    let sync_error = sync_once(&start).err();
    let state = store::read(git)?;
    let query = search.map(str::to_lowercase);
    let mut entries = Vec::new();
    for (machine_id, snapshot) in &state.sessions {
        if machine.is_some_and(|wanted| wanted != machine_id) {
            continue;
        }
        for session in &snapshot.sessions {
            if agent.is_some_and(|wanted| wanted != session.agent) {
                continue;
            }
            let address = format!("{}/{}", session.agent, session.session);
            let haystack = format!("{machine_id} {address} {}", session.dir).to_lowercase();
            if query
                .as_ref()
                .is_some_and(|wanted| !haystack.contains(wanted))
            {
                continue;
            }
            entries.push(json!({
                "machine": machine_id,
                "agent": session.agent,
                "session": session.session,
                "to_agent": address,
                "dir": session.dir,
                "idle_since": session.idle_since,
                "snapshot_at": snapshot.seen_at,
                "local": machine_id == &local_machine,
            }));
        }
    }
    let report = json!({
        "ok": true,
        "sessions": &entries,
        "fresh": sync_error.is_none(),
        "sync_error": sync_error.clone(),
    });
    let mut text = if entries.is_empty() {
        "没有找到已上报的会话".to_string()
    } else {
        entries
            .iter()
            .map(|entry| {
                let state = if entry["idle_since"].is_null() {
                    "忙碌"
                } else {
                    "闲置"
                };
                format!(
                    "{} {} {} {} snapshot_at={}",
                    entry["machine"].as_str().unwrap_or(""),
                    entry["to_agent"].as_str().unwrap_or(""),
                    state,
                    entry["dir"].as_str().unwrap_or(""),
                    entry["snapshot_at"].as_i64().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some(error) = sync_error {
        text.push_str(&format!("\n同步未完成，会话列表可能不是最新的：{error}"));
    }
    cli.global.say(report, text);
    Ok(())
}

fn refresh_local_sessions(git: &Git, start: &Path, machine: &str) -> Result<()> {
    let sessions = current_sessions(start);
    store::update(git, &mut |state| {
        state.set_sessions(machine.to_owned(), sessions.clone(), now());
        Ok(())
    })?;
    Ok(())
}

fn current_sessions(start: &Path) -> Vec<AgentSession> {
    let Some((_, status)) = aigit_plugin_kit::aigit::json(start, &["agent", "status", "--json"])
    else {
        return Vec::new();
    };
    status["dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let session = entry["session"].as_str()?.trim();
            let agent = entry["agent"].as_str()?.trim();
            let dir = entry["dir"].as_str()?.trim();
            if session.is_empty()
                || agent.is_empty()
                || dir.is_empty()
                || !entry["session_ended"].is_null()
            {
                return None;
            }
            Some(AgentSession {
                agent: agent.to_string(),
                session: session.to_string(),
                dir: dir.to_string(),
                idle_since: entry["idle"].as_i64(),
            })
        })
        .collect()
}

fn deliver_messages(
    start: &Path,
    messages: &[&aigit_max_kit::Message],
    agent_filter: Option<&str>,
) -> Vec<Value> {
    // 同步可能花一段时间，实际投递只用此刻本机仍登记的会话。
    let filter = agent_filter.map(split_address);
    let local = current_sessions(start);
    messages
        .iter()
        .map(|message| {
            let text = format_message(message);
            let key = format!("aigit-message:{}", message.id);
            let mut attempts = Vec::new();
            for recipient in &local {
                let AgentSession {
                    agent,
                    session,
                    dir,
                    ..
                } = recipient;
                if filter
                    .is_some_and(|(host, id)| host != agent || id.is_some_and(|id| id != session))
                    || !message.matches(agent, Some(session))
                {
                    continue;
                }
                let request = TellReq {
                    target: TellTarget::LocalDir(dir),
                    key: &key,
                    action: TellAction::Say {
                        text: &text,
                        todo: true,
                        paths: &[],
                        version: None,
                        main: None,
                    },
                };
                let result = send_tell(start, &request);
                attempts.push(json!({
                    "dir": dir, "agent": agent, "session": session,
                    "outcome": tell_outcome(&result.outcome), "answer": result.answer,
                }));
            }
            json!({"id":message.id,"attempts":attempts})
        })
        .collect()
}

fn format_message(message: &aigit_max_kit::Message) -> String {
    let sender = message.from_agent.as_deref().map_or_else(
        || message.from_machine.clone(),
        |agent| format!("{} / {agent}", message.from_machine),
    );
    format!("来自 {sender} 的跨机器消息：{}", message.body)
}

fn tell_outcome(outcome: &TellOutcome) -> Value {
    match outcome {
        TellOutcome::Delivered { confirmed } => json!({"status":"delivered","confirmed":confirmed}),
        TellOutcome::NoAgent => json!({"status":"no_agent"}),
        TellOutcome::NoPaths => json!({"status":"no_paths"}),
        TellOutcome::DirGone => json!({"status":"dir_gone"}),
        TellOutcome::DirRemote => json!({"status":"dir_remote"}),
        TellOutcome::DirUnknown => json!({"status":"dir_unknown"}),
        TellOutcome::Failed { code, message } => {
            json!({"status":"failed","code":code,"message":message})
        }
    }
}
