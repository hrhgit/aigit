//! 只从本机中心取快照、导入已经收下的版本。所有远端操作由调用方完成。
mod join;
mod offer;
mod theirs;
mod theirs_receive;

use aigit_multi_kit::{CenterConn, Repo, change_owner, landed::LandedQuery, manifest, refs};
use aigit_plugin_kit::settings::{self, Kind, Scope, Setting};
use aigit_plugin_kit::{Global, Result, err, now, short_id};
use clap::{Parser, Subcommand};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Parser)]
#[command(
    name = "aigit-versions",
    version,
    about = "共享各台机器正在做的版本，交给本机中心发现冲突"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 在当前工作目录接续本机已收到的外机草稿
    Join {
        #[arg(value_name = "改动号")]
        change: String,
    },
    /// 在已接入多机的仓库启用草稿收发
    Install {
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// 停用草稿收发，其他插件仍可共享结论
    Uninstall {
        #[arg(short = 'n', long)]
        dry_run: bool,
    },
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    #[command(hide = true)]
    MultiFacts,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Operation {
    Offer {
        shared: Option<String>,
        keep_days: u64,
        now: i64,
    },
    Receive {
        remote: String,
        sources: BTreeMap<String, String>,
        targets: Vec<(String, String)>,
    },
}

#[derive(Deserialize)]
struct Request {
    protocol: u32,
    machine: String,
    main: String,
    #[serde(flatten)]
    operation: Operation,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["multi-facts"]);
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-versions", &e, 1);
    }
}

const DRAFTS: &str = "aigit-multi.drafts";

fn dispatch(cli: &Cli) -> Result<()> {
    if matches!(cli.command, Cmd::Settings) {
        let title = "还没落地的改动";
        let all = [
            Setting::new(Scope::Repo, Kind::Switch, DRAFTS, "共享", title)
                .default("true")
                .written("v1:versions", "off"),
        ];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let repo = Repo::discover(&cli.global.start()?, false)?;
    match cli.command {
        Cmd::Join { ref change } => {
            let result = join::run(&repo, &cli.global.start()?, change)?;
            cli.global.say(
                &result,
                format!(
                    "已接续 {} 的版本 {}，本机版本 {}",
                    result["source"]["change"].as_str().unwrap_or_default(),
                    result["source"]["version"].as_str().unwrap_or_default(),
                    result["version"].as_str().unwrap_or_default()
                ),
            );
        }
        Cmd::MultiFacts => {
            let request = serde_json::from_reader(std::io::stdin().lock())?;
            let reply = exchange(&repo, request)?;
            println!("{reply}");
        }
        Cmd::Settings => unreachable!("上面已经答完"),
        Cmd::Install { dry_run } | Cmd::Uninstall { dry_run } => {
            let enable = matches!(cli.command, Cmd::Install { .. });
            let current = repo.config(DRAFTS)?;
            let wanted = if enable { "v1:versions" } else { "off" };
            if enable && !repo.config_bool("aigit-multi.versions", true)? {
                return err("config", "当前仓库只共用主干，请先在专用远端启用现状单");
            }
            let changed = current.as_deref().unwrap_or("v1:versions") != wanted;
            if changed && !dry_run && !settings::turn(&repo, &cli.global.start()?, DRAFTS, enable)?
            {
                repo.set_local_config(DRAFTS, wanted)?;
            }
            let action = if enable { "启用" } else { "停用" };
            let when = if dry_run { "将" } else { "已" };
            cli.global.say(
                json!({"ok":true,"changed":changed,"dry_run":dry_run,"enabled":enable}),
                format!("aigit-versions：{when}{action}草稿同步，下一轮生效"),
            );
        }
    }
    Ok(())
}

fn exchange(repo: &Repo, request: Request) -> Result<Value> {
    if request.protocol != 1 {
        return err("protocol", "版本收发需要 multi-facts v1");
    }
    let mut center = CenterConn::new(&repo.common_dir);
    let machine = request.machine.as_str();
    let main = request.main.as_str();
    match request.operation {
        Operation::Offer {
            shared,
            keep_days,
            now,
        } => {
            let result = offer::collect(
                repo,
                &mut center,
                &LandedQuery {
                    self_machine: machine,
                    local_main: main,
                    shared_main: shared.as_deref(),
                    keep_days,
                    now_secs: now,
                    on_disk: false,
                },
            )?;
            Ok(json!({"ok":true,"protocol":1,"op":"offer","result":result}))
        }
        Operation::Receive {
            remote,
            sources,
            targets,
        } => {
            let (_, _, open) = center.open_changes(&["dir"], false)?;
            let result = theirs::apply(
                repo,
                &mut center,
                &theirs::TheirsInput {
                    remote_name: &remote,
                    self_machine: machine,
                    local_main: main,
                    open_changes: &open,
                    targets: &targets,
                    all_accepted: &sources,
                },
                &mut BTreeMap::new(),
            )?;
            Ok(json!({"ok":true,"protocol":1,"op":"receive","result":result}))
        }
    }
}
