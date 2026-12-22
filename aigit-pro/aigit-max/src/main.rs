//! 共享黑板与智能体直连消息的命令行工具。
mod provider;
mod store;

use aigit_max_kit::SharedState;
use aigit_plugin_kit::{Global, Result, err, git::Git};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::path::Path;

const FACT_KEY: &str = "aigit-multi.fact.max";

#[derive(Parser)]
#[command(name = "aigit-max", version, about = "共享黑板与智能体通信")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 启用或停用共享黑板与消息交换
    Setup {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, conflicts_with = "dry_run")]
        remove: bool,
    },
    /// 读写所有已接入机器共享的键值板
    Board {
        #[command(subcommand)]
        command: BoardCommand,
    },
    /// 给另一台机器上的智能体发消息并列出本机收件箱
    Message {
        #[command(subcommand)]
        command: MessageCommand,
    },
    #[command(hide = true)]
    MultiFacts,
}

#[derive(Subcommand)]
enum BoardCommand {
    Read {
        key: String,
    },
    List,
    Write {
        key: String,
        value: String,
        #[arg(long)]
        note: Option<String>,
    },
    Delete {
        key: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// 查看完整历史或某个键的历史
    Log {
        key: Option<String>,
    },
    /// 查看一次历史更新
    Show {
        id: String,
    },
    /// 查看指定历史版本时的整个黑板
    At {
        id: String,
    },
    /// 把某次更新写成新的当前更新
    Restore {
        id: String,
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Subcommand)]
enum MessageCommand {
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
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["multi-facts"]);
    if let Err(error) = dispatch(&cli) {
        cli.global.fail("aigit-max", &error, 1);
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
        Command::Setup { dry_run, remove } => setup(cli, &git, *dry_run, *remove)?,
        Command::Board { command } => board(cli, &git, command)?,
        Command::Message { command } => message(cli, &git, command)?,
        Command::MultiFacts => unreachable!(),
    }
    Ok(())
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
        (true, false) => "将启用共享黑板和消息同步",
        (false, false) => "已启用共享黑板和消息同步",
        (true, true) => "将停用共享黑板和消息同步",
        (false, true) => "已停用共享黑板和消息同步",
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
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
    if output.status.success() && response["ok"] == true {
        Ok(())
    } else {
        let code = response["error"].as_str().unwrap_or("sync");
        let message = response["message"].as_str().unwrap_or("同步未完成");
        Err(format!("{code}: {message}"))
    }
}

fn board(cli: &Cli, git: &Git, command: &BoardCommand) -> Result<()> {
    let local_machine = machine_id(&cli.global.start()?)?;
    match command {
        BoardCommand::Read { key } => {
            let sync_error = sync_once(&cli.global.start()?).err();
            let state = store::read(git)?;
            let value = state.board_value(key);
            let report = json!({"ok":true,"key":key,"value":value,"fresh":sync_error.is_none(),"sync_error":sync_error.clone()});
            let mut text = value.unwrap_or("（没有这个键）").to_string();
            if let Some(error) = sync_error {
                text.push_str(&format!("\n同步未完成，当前显示本机已有内容：{error}"));
            }
            cli.global.say(report, text);
        }
        BoardCommand::List => {
            let sync_error = sync_once(&cli.global.start()?).err();
            let state = store::read(git)?;
            let board = state.visible_board();
            let report = json!({"ok":true,"board":board,"fresh":sync_error.is_none(),"sync_error":sync_error.clone()});
            let mut text = format!("共享板有 {} 项", board.len());
            if let Some(error) = sync_error {
                text.push_str(&format!("，当前显示本机已有内容：{error}"));
            }
            cli.global.say(report, text);
        }
        BoardCommand::Write { key, value, note } => {
            if key.is_empty() {
                return err("argument", "黑板键不能为空");
            }
            let agent = std::env::var("AIGIT_AGENT").ok();
            let note = note.clone().unwrap_or_else(|| format!("set {key}"));
            let change = store::update(git, &mut |state| {
                Ok(state.write_board(
                    &local_machine,
                    agent.clone(),
                    key.clone(),
                    Some(value.clone()),
                    note.clone(),
                    aigit_plugin_kit::now(),
                ))
            })?;
            let sync_after = sync_once(&cli.global.start()?).err();
            let effective_value = store::read(git)?.board_value(key).map(str::to_string);
            let report = json!({"ok":true,"change":change,"key":key,"value":value,"effective_value":effective_value,"sync_after":sync_after.clone()});
            let mut text = if effective_value.as_deref() == Some(value.as_str()) {
                format!("已写入黑板键 {key}")
            } else {
                format!("已保存黑板键 {key}，合并后当前值不同")
            };
            if let Some(error) = sync_after {
                text.push_str(&format!("，同步未完成：{error}"));
            }
            cli.global.say(report, text);
        }
        BoardCommand::Delete { key, note } => {
            let agent = std::env::var("AIGIT_AGENT").ok();
            let note = note.clone().unwrap_or_else(|| format!("delete {key}"));
            let change = store::update(git, &mut |state| {
                Ok(state.write_board(
                    &local_machine,
                    agent.clone(),
                    key.clone(),
                    None,
                    note.clone(),
                    aigit_plugin_kit::now(),
                ))
            })?;
            let sync_after = sync_once(&cli.global.start()?).err();
            let deleted = store::read(git)?.board_value(key).is_none();
            let report = json!({"ok":true,"change":change,"key":key,"deleted":deleted,"sync_after":sync_after.clone()});
            let mut text = if deleted {
                format!("已删除黑板键 {key}")
            } else {
                format!("已保存删除记录，合并后该键仍有值")
            };
            if let Some(error) = sync_after {
                text.push_str(&format!("，同步未完成：{error}"));
            }
            cli.global.say(report, text);
        }
        BoardCommand::Log { key } => {
            let sync_error = sync_once(&cli.global.start()?).err();
            let state = store::read(git)?;
            let changes = state.board_log(key.as_deref());
            let mut text = format!("黑板历史有 {} 条记录", changes.len());
            if let Some(error) = &sync_error {
                text.push_str(&format!("，当前结果可能不是最新的：{error}"));
            }
            cli.global.say(
                json!({"ok":true,"changes":changes,"fresh":sync_error.is_none(),"sync_error":sync_error.clone()}),
                text,
            );
        }
        BoardCommand::Show { id } => {
            let state = store::read(git)?;
            let change = state
                .board_change(id)
                .ok_or_else(|| aigit_plugin_kit::Error::new("not_found", "黑板历史版本不存在"))?;
            cli.global.say(
                json!({"ok":true,"change":change}),
                format!(
                    "{} {} = {} ({})",
                    change.id,
                    change.key,
                    change.value.as_deref().unwrap_or("（已删除）"),
                    change.note
                ),
            );
        }
        BoardCommand::At { id } => {
            let state = store::read(git)?;
            let board = state
                .board_at(id)
                .map_err(|message| aigit_plugin_kit::Error::new("not_found", message))?;
            cli.global.say(
                json!({"ok":true,"at":id,"board":board}),
                format!("历史版本 {id} 有 {} 个键", board.len()),
            );
        }
        BoardCommand::Restore { id, note } => {
            let state = store::read(git)?;
            let target = state
                .board_change(id)
                .cloned()
                .ok_or_else(|| aigit_plugin_kit::Error::new("not_found", "黑板历史版本不存在"))?;
            let agent = std::env::var("AIGIT_AGENT").ok();
            let note = note
                .clone()
                .unwrap_or_else(|| format!("restore {}", target.id));
            let change = store::update(git, &mut |state| {
                Ok(state.write_board(
                    &local_machine,
                    agent.clone(),
                    target.key.clone(),
                    target.value.clone(),
                    note.clone(),
                    aigit_plugin_kit::now(),
                ))
            })?;
            let sync_after = sync_once(&cli.global.start()?).err();
            let report = json!({"ok":true,"restored":target.id,"change":change,"sync_after":sync_after.clone()});
            let text = sync_after.map_or_else(
                || format!("已恢复 {} 的值，新记录为 {}", target.key, change.id),
                |error| format!("已保存恢复记录 {}，尚未同步：{error}", change.id),
            );
            cli.global.say(report, text);
        }
    }
    Ok(())
}

fn message(cli: &Cli, git: &Git, command: &MessageCommand) -> Result<()> {
    let local_machine = machine_id(&cli.global.start()?)?;
    match command {
        MessageCommand::Send {
            to_machine,
            body,
            to_agent,
            from_agent,
        } => {
            if to_machine.len() != 32 || !to_machine.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return err("argument", "收件机器需要完整的 32 位机器号");
            }
            let from_agent = from_agent
                .clone()
                .or_else(|| std::env::var("AIGIT_AGENT").ok());
            let sent = store::update(git, &mut |state| {
                Ok(state.send(
                    &local_machine,
                    from_agent.clone(),
                    to_machine.clone(),
                    to_agent.clone(),
                    body.clone(),
                ))
            })?;
            let sync_after = sync_once(&cli.global.start()?).err();
            let report = json!({"ok":true,"message":sent,"sync_after":sync_after.clone()});
            let text = sync_after.map_or_else(
                || format!("已发送消息 {}", sent.id),
                |error| format!("消息 {} 已保存在本机，尚未同步：{error}", sent.id),
            );
            cli.global.say(report, text);
        }
        MessageCommand::Inbox { agent } => {
            let sync_error = sync_once(&cli.global.start()?).err();
            let current_agent = agent.clone().or_else(|| std::env::var("AIGIT_AGENT").ok());
            let state: SharedState = store::read(git)?;
            let messages = state.inbox(&local_machine, current_agent.as_deref());
            let report = json!({"ok":true,"messages":messages,"fresh":sync_error.is_none(),"sync_error":sync_error.clone()});
            let mut text = format!("收件箱有 {} 条消息", messages.len());
            if let Some(error) = sync_error {
                text.push_str(&format!("，当前结果可能不是最新的：{error}"));
            }
            cli.global.say(report, text);
        }
    }
    Ok(())
}
