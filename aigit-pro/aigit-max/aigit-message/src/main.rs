//! 跨机器消息插件。
mod provider;
mod store;

use aigit_max_kit::MessageState;
use aigit_plugin_kit::aigit::{TellAction, TellOutcome, TellReq, TellTarget, send_tell};
use aigit_plugin_kit::{Global, Result, err, git::Git};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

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
    Send {
        to_machine: String,
        body: String,
        #[arg(long)]
        to_agent: Option<String>,
        #[arg(long)]
        from_agent: Option<String>,
    },
    Inbox {
        #[arg(long)]
        agent: Option<String>,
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
            from_agent,
        } => send(
            cli,
            &git,
            to_machine,
            body,
            to_agent.as_deref(),
            from_agent.as_deref(),
        ),
        Command::Inbox { agent } => inbox(cli, &git, agent.as_deref()),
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
        store::update(git, &mut |state| {
            state
                .validate()
                .map_err(|message| aigit_plugin_kit::Error::new("format", message))?;
            Ok(())
        })?;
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
    let sent = store::update(git, &mut |state| {
        Ok(state.send(
            &local_machine,
            from_agent.clone(),
            to_machine.to_string(),
            to_agent.map(str::to_string),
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
    let sync_error = sync_once(&start).err();
    let local_machine = machine_id(&start)?;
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

fn deliver_messages(
    start: &Path,
    messages: &[&aigit_max_kit::Message],
    agent_filter: Option<&str>,
) -> Vec<Value> {
    let dirs = local_agent_dirs(start, agent_filter);
    messages
        .iter()
        .map(|message| {
            let target = message.to_agent.as_deref().or(agent_filter);
            let mut attempts = Vec::new();
            for (dir, session) in &dirs {
                if target.is_some_and(|target| !matches_agent(target, session.as_deref())) {
                    continue;
                }
                let text = format_message(message);
                let key = format!("aigit-message:{}", message.id);
                let dir_text = dir.to_string_lossy().into_owned();
                let request = TellReq {
                    target: TellTarget::LocalDir(&dir_text),
                    key: &key,
                    action: TellAction::Say { text: &text, todo: true, paths: &[], version: None, main: None },
                };
                let result = send_tell(start, &request);
                attempts.push(json!({"dir":dir,"session":session,"outcome":tell_outcome(&result.outcome),"answer":result.answer}));
            }
            json!({"id":message.id,"attempts":attempts})
        })
        .collect()
}

fn local_agent_dirs(start: &Path, agent_filter: Option<&str>) -> Vec<(PathBuf, Option<String>)> {
    let mut found = Vec::new();
    if let Some((_, status)) = aigit_plugin_kit::aigit::json(start, &["agent", "status", "--json"])
        && let Some(dirs) = status["dirs"].as_array()
    {
        for entry in dirs {
            let Some(dir) = entry["dir"].as_str() else {
                continue;
            };
            let session = entry["session"].as_str().map(str::to_string);
            if agent_filter.is_some_and(|target| !matches_agent(target, session.as_deref())) {
                continue;
            }
            found.push((PathBuf::from(dir), session));
        }
    }
    if found.is_empty()
        && let Ok(agent) = std::env::var("AIGIT_AGENT")
        && agent_filter
            .is_none_or(|target| target == agent || target.ends_with(agent.trim_start_matches('/')))
    {
        found.push((start.to_path_buf(), Some(agent)));
    }
    found
}

fn matches_agent(target: &str, session: Option<&str>) -> bool {
    let Some(session) = session.filter(|session| !session.is_empty()) else {
        return false;
    };
    target == session
        || target
            .rsplit_once('/')
            .is_some_and(|(_, suffix)| suffix == session)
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
