//! 跨机器消息插件。
mod delivery;
mod provider;
mod sessions;
mod store;
mod target;
mod turns;

use aigit_max_kit::{MessageState, split_address, valid_agent_type};
use aigit_plugin_kit::settings::{self, Kind, Scope, Setting, shared, shared_refresh};
use aigit_plugin_kit::{Global, Result, err, git::Git};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::Path;

const FACT_KEY: &str = "aigit-multi.fact.message";
const REFRESH_KEY: &str = "aigit-multi.factRefresh.message";
const REFRESH_SECONDS: &str = "60";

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
    /// 给机器发消息，默认新开会话。指定已有会话时优先插话。
    Send {
        /// 机器名、完整机器号，或全局唯一的会话标题。
        to_machine: String,
        /// 消息正文。
        body: String,
        /// 收件 Agent 类型或 类型/会话号。仅当收件机公布了默认类型时可省略。
        #[arg(long)]
        to_agent: Option<String>,
        /// 投给已有会话，写会话号或标题。省略时新开会话。
        #[arg(long)]
        to_session: Option<String>,
        /// 发件身份，默认取 AIGIT_AGENT，未设置时只标机器。
        #[arg(long)]
        from_agent: Option<String>,
    },
    /// 查看消息与投递结果
    Inbox {
        #[arg(long)]
        agent: Option<String>,
    },
    /// 核对收件机器上报的记录中是否已有这条消息
    Status { id: String },
    /// 列出各机器上报的会话，优先按标题查找。
    Sessions {
        /// 机器名或完整机器号。
        #[arg(long)]
        machine: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        /// 搜索标题、会话号、宿主、机器号或工作目录。
        #[arg(long)]
        search: Option<String>,
    },
    /// 查看已保存在本机的各机器请求概况。
    Turns,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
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
    if matches!(cli.command, Command::Settings) {
        let all = [
            shared("message", false, "跨机器消息"),
            shared_refresh("message", REFRESH_SECONDS, "隔多少秒整理一次会话名单"),
            Setting::new(
                Scope::Machine,
                Kind::Text,
                "aigit-message.defaultAgent",
                "消息",
                "发来的消息没写收件 agent 时用哪家，如 codex",
            ),
        ];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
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
        Command::Status { id } => status(cli, &git, id),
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
        Command::Turns => turns::command(&cli.global, &git, &start),
        Command::MultiFacts | Command::Settings => unreachable!(),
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
    let fact_changed = current.as_deref().unwrap_or("off") != wanted;
    let interval = if remove { "0" } else { REFRESH_SECONDS };
    let managed = settings::managed(git)?;
    // 仓库统一管设置时，间隔跟着仓库里的开关走。
    let refresh_changed =
        !managed && git.config(REFRESH_KEY)?.as_deref().unwrap_or("0") != interval;
    if fact_changed && !dry_run && !settings::turn(git, &cli.global.start()?, FACT_KEY, !remove)? {
        git.set_local_config(FACT_KEY, wanted)?;
    }
    if !remove && !dry_run {
        let start = cli.global.start()?;
        sessions::refresh(git, &start, &machine_id(&start)?)?;
    }
    if refresh_changed && !dry_run {
        git.set_local_config(REFRESH_KEY, interval)?;
    }
    let changed = fact_changed || refresh_changed;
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
    let from_agent = from_agent
        .map(str::to_string)
        .or_else(|| std::env::var("AIGIT_AGENT").ok());
    if let Some(agent) = to_agent {
        let (host, id) = split_address(agent);
        if !valid_agent_type(host) || id == Some("") || (id.is_some() && to_session.is_some()) {
            return err(
                "argument",
                "请使用 --to-agent 类型 --to-session 会话号，或 --to-agent 类型/会话号",
            );
        }
    }
    if to_session.is_some_and(|query| query.trim().is_empty()) {
        return err("argument", "收件会话号不能为空");
    }
    if to_agent.is_none() {
        if let Err(error) = sync_once(&start) {
            return err(
                "to_agent_required",
                format!("无法同步收件机默认值，请填写 --to-agent 类型：{error}"),
            );
        }
    } else if !target::is_machine_id(to_machine) || to_session.is_some() {
        let _ = sync_once(&start);
    }
    let state = sessions::directory(git)?;
    let target = target::resolve(
        &start,
        &state,
        to_machine,
        to_session,
        to_agent,
        |machine| target::receiver_default(git, &start, machine),
    )?
    .with_session_default()?;
    if !target::is_machine_id(&target.machine) {
        return err("target_lookup", "收件机器没有有效的 32 位机器号");
    }
    let local_machine = machine_id(&start)?;
    let sent = store::update(git, &mut |state| {
        Ok(state.send(
            &local_machine,
            from_agent.clone(),
            target.machine.clone(),
            Some(target.to_agent.clone()),
            target.to_session.clone(),
            body.to_string(),
        ))
    })?;
    let sync_after = sync_once(&start).err();
    let report = json!({"ok":true,"message":sent,"sync_after":sync_after.clone()});
    let text = sync_after.map_or_else(
        || {
            format!(
                "消息 {} 已保存，同步命令已完成。用 aigit message status {} 核对收件机器",
                sent.id, sent.id
            )
        },
        |error| format!("消息 {} 已保存在本机，尚未同步：{error}", sent.id),
    );
    cli.global.say(report, text);
    Ok(())
}

fn status(cli: &Cli, git: &Git, id: &str) -> Result<()> {
    let start = cli.global.start()?;
    let sync_error = sync_once(&start).err();
    let state = store::read(git)?;
    let Some(message) = state.messages.get(id) else {
        return err("message_not_found", format!("本机没有消息 {id}"));
    };
    let oid = target::message_oid(&start, &message.to_machine)?;
    let observed = match &oid {
        Some(oid) => store::published(git, oid)?
            .messages
            .get(id)
            .is_some_and(|published| published.same_message(message)),
        None => false,
    };
    let mut text = if observed {
        format!("收件机器已上报消息 {id}，会话是否读到仍需对方确认")
    } else {
        format!("尚未从收件机器的记录确认消息 {id}")
    };
    if let Some(error) = &sync_error {
        text.push_str(&format!("，当前结果可能不是最新的：{error}"));
    }
    cli.global.say(
        json!({
            "ok":true,"id":id,"to_machine":message.to_machine,"to_session":message.target_session(),
            "status":if observed {"machine_received"} else {"unconfirmed"},
            "target_fact":oid,"fresh":sync_error.is_none(),"sync_error":sync_error
        }),
        text,
    );
    Ok(())
}

fn inbox(cli: &Cli, git: &Git, agent: Option<&str>) -> Result<()> {
    let start = cli.global.start()?;
    let local_machine = machine_id(&start)?;
    let sync_error = sync_once(&start).err();
    let env_agent = std::env::var("AIGIT_AGENT").ok();
    let current_agent = agent.or(env_agent.as_deref());
    let state: MessageState = store::read(git)?;
    let messages = state.inbox(&local_machine, current_agent);
    let deliveries = delivery::deliver(git, &start, &messages, current_agent)?;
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
    let history_errors = sessions::refresh(git, &start, &local_machine)?;
    let sync_error = sync_once(&start).err();
    let state = sessions::directory(git)?;
    let machine = match machine.map(str::trim) {
        Some(name) => {
            Some(target::find_machine(&start, name)?.ok_or_else(|| target::unknown_machine(name))?)
        }
        None => None,
    };
    let query = search
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase);
    let mut entries = Vec::new();
    for (machine_id, snapshot) in &state.sessions {
        if machine.as_ref().is_some_and(|wanted| wanted != machine_id) {
            continue;
        }
        for session in &snapshot.sessions {
            if agent.is_some_and(|wanted| wanted != session.agent) {
                continue;
            }
            let address = format!("{}/{}", session.agent, session.session);
            let Some(rank) = sessions::search_rank(session, machine_id, query.as_deref()) else {
                continue;
            };
            entries.push((
                rank,
                json!({
                    "machine": machine_id,
                    "agent": session.agent,
                    "session": session.session,
                    "title": session.title,
                    "to_agent": address,
                    "dir": session.dir,
                    "idle_since": session.idle_since,
                    "snapshot_at": snapshot.seen_at,
                    "local": machine_id == &local_machine,
                }),
            ));
        }
    }
    entries.sort_by_key(|(rank, _)| *rank);
    let entries: Vec<_> = entries.into_iter().map(|(_, entry)| entry).collect();
    let report = json!({
        "ok": true,
        "sessions": &entries,
        "default_agents": &state.default_agents,
        "capabilities": &state.capabilities,
        "fresh": sync_error.is_none(),
        "sync_error": sync_error.clone(),
        "history_errors": &history_errors,
        "extension_errors": &state.errors,
    });
    let mut text = if entries.is_empty() {
        "没有找到已上报的会话".to_string()
    } else {
        entries
            .iter()
            .map(|entry| {
                let state = if entry["idle_since"].is_null() {
                    "状态未知"
                } else {
                    "闲置"
                };
                let address = entry["to_agent"].as_str().unwrap_or("");
                let label = match entry["title"].as_str() {
                    Some(title) => {
                        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                        let title = title.replace(char::is_control, "");
                        format!("{title} ({address})")
                    }
                    None => address.to_owned(),
                };
                format!(
                    "{}  {}  {}  {}  snapshot_at={}",
                    label,
                    entry["machine"].as_str().unwrap_or(""),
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
    if !state.errors.is_empty() {
        text.push_str(&format!(
            "\n{} 份目录报告无法读取，详见 --json 的 extension_errors",
            state.errors.len()
        ));
    }
    if !history_errors.is_empty() {
        text.push_str(&format!("\n{} 个宿主历史读取有误", history_errors.len()));
    }
    cli.global.say(report, text);
    Ok(())
}
