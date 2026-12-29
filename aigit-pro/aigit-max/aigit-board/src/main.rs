//! 共享黑板插件。
mod provider;
mod store;

use aigit_plugin_kit::settings::{self, shared};
use aigit_plugin_kit::{Global, Result, err, git::Git};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::path::Path;

const FACT_KEY: &str = "aigit-multi.fact.board";

#[derive(Parser)]
#[command(name = "aigit-board", version, about = "跨机器共享黑板")]
struct Cli {
    #[command(flatten)]
    global: Global,
    /// 查看黑板时先运行一次同步。
    #[arg(long, global = true)]
    refresh: bool,
    /// 写入黑板后等待同步完成。
    #[arg(long, global = true)]
    wait: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 启用或停用共享黑板
    Setup {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, conflicts_with = "dry_run")]
        remove: bool,
    },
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
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    #[command(hide = true)]
    MultiFacts,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["multi-facts"]);
    if let Err(error) = dispatch(&cli) {
        cli.global.fail("aigit-board", &error, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    if matches!(cli.command, Command::Settings) {
        let all = [shared("board", false, "共享黑板")];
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
        Command::MultiFacts | Command::Settings => unreachable!(),
        command => board(cli, &git, command),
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
    if changed && !dry_run && !settings::turn(git, &cli.global.start()?, FACT_KEY, !remove)? {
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
        (true, false) => "将启用共享黑板同步",
        (false, false) => "已启用共享黑板同步",
        (true, true) => "将停用共享黑板同步",
        (false, true) => "已停用共享黑板同步",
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

fn board(cli: &Cli, git: &Git, command: &Command) -> Result<()> {
    let start = cli.global.start()?;
    let sync_error = cli.refresh.then(|| sync_once(&start).err()).flatten();
    match command {
        Command::Read { key } => {
            let state = store::read(git)?;
            let value = state.board_value(key);
            let report = json!({"ok":true,"key":key,"value":value,"fresh":cli.refresh && sync_error.is_none(),"sync_error":sync_error.clone()});
            let mut text = value.unwrap_or("（没有这个键）").to_string();
            if let Some(error) = sync_error {
                text.push_str(&format!("\n同步未完成，当前显示本机已有内容：{error}"));
            }
            cli.global.say(report, text);
        }
        Command::List => {
            let state = store::read(git)?;
            let board = state.visible_board();
            let report = json!({"ok":true,"board":board,"fresh":cli.refresh && sync_error.is_none(),"sync_error":sync_error.clone()});
            let mut text = format!("共享板有 {} 项", board.len());
            if let Some(error) = sync_error {
                text.push_str(&format!("，当前显示本机已有内容：{error}"));
            }
            cli.global.say(report, text);
        }
        Command::Write { key, value, note } => {
            if key.is_empty() {
                return err("argument", "黑板键不能为空");
            }
            let local_machine = machine_id(&start)?;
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
            let sync_after = cli.wait.then(|| sync_once(&start).err()).flatten();
            let effective_value = store::read(git)?.board_value(key).map(str::to_string);
            let report = json!({"ok":true,"change":change,"key":key,"value":value,"effective_value":effective_value,"pending":!cli.wait || sync_after.is_some(),"sync_after":sync_after.clone()});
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
        Command::Delete { key, note } => {
            let local_machine = machine_id(&start)?;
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
            let sync_after = cli.wait.then(|| sync_once(&start).err()).flatten();
            let deleted = store::read(git)?.board_value(key).is_none();
            let report = json!({"ok":true,"change":change,"key":key,"deleted":deleted,"pending":!cli.wait || sync_after.is_some(),"sync_after":sync_after.clone()});
            let mut text = if deleted {
                format!("已删除黑板键 {key}")
            } else {
                "已保存删除记录，合并后该键仍有值".to_string()
            };
            if let Some(error) = sync_after {
                text.push_str(&format!("，同步未完成：{error}"));
            }
            cli.global.say(report, text);
        }
        Command::Log { key } => {
            let state = store::read(git)?;
            let changes = state.board_log(key.as_deref());
            let mut text = format!("黑板历史有 {} 条记录", changes.len());
            if let Some(error) = &sync_error {
                text.push_str(&format!("，当前结果可能不是最新的：{error}"));
            }
            cli.global.say(
                json!({"ok":true,"changes":changes,"fresh":cli.refresh && sync_error.is_none(),"sync_error":sync_error.clone()}),
                text,
            );
        }
        Command::Show { id } => {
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
        Command::At { id } => {
            let state = store::read(git)?;
            let board = state
                .board_at(id)
                .map_err(|message| aigit_plugin_kit::Error::new("not_found", message))?;
            cli.global.say(
                json!({"ok":true,"at":id,"board":board}),
                format!("历史版本 {id} 有 {} 个键", board.len()),
            );
        }
        Command::Restore { id, note } => {
            let state = store::read(git)?;
            let target = state
                .board_change(id)
                .cloned()
                .ok_or_else(|| aigit_plugin_kit::Error::new("not_found", "黑板历史版本不存在"))?;
            let local_machine = machine_id(&start)?;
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
            let sync_after = cli.wait.then(|| sync_once(&start).err()).flatten();
            let report = json!({"ok":true,"restored":target.id,"change":change,"pending":!cli.wait || sync_after.is_some(),"sync_after":sync_after.clone()});
            let text = sync_after.map_or_else(
                || format!("已恢复 {} 的值，新记录为 {}", target.key, change.id),
                |error| format!("已保存恢复记录 {}，尚未同步：{error}", change.id),
            );
            cli.global.say(report, text);
        }
        Command::Setup { .. } | Command::MultiFacts | Command::Settings => unreachable!(),
    }
    Ok(())
}
