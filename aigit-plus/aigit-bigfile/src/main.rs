//! `aigit-bigfile`：大文件和热点文件。

use aigit_bigfile::git::Repo;
use aigit_bigfile::{NAME, REGISTER_POINTS, Result, config::Config, events, rules, status, task};
use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::{format_point_keys, set_registered_points_with_events};
use aigit_plugin_kit::settings;
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::Read;

fn install_about() -> String {
    format!(
        "登记到 {}，开始提醒和数热度",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!("从 {} 撤掉登记", format_point_keys(REGISTER_POINTS))
}

#[derive(Parser)]
#[command(
    name = "aigit-bigfile",
    version,
    about = "大文件和热点文件：给规范、提醒 agent、列热点、出拆分任务"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 打印给 agent 看的规范，数字按配置的上限填
    Rules,
    #[command(about = install_about())]
    Install,
    #[command(about = uninstall_about())]
    Uninstall,
    /// 热点文件、现在适不适合拆、没交出去的话
    Status {
        /// 只核对登记和没交出去的话，略过热点榜
        #[arg(long)]
        summary: bool,
    },
    /// 打印一个文件的拆分任务
    Task {
        /// 仓库里的路径
        path: String,
    },
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 由 aigit 调用：标准输入一行一个事件
    #[command(name = "on-event")]
    OnEvent,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-bigfile", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    if let Cmd::Settings = cli.cmd {
        let all = aigit_bigfile::config::settings();
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let repo = Repo::discover(&cli.global.start()?)?;
    // 每条命令给出 JSON 和给人看的文字，按 `--json` 打印其中一个。
    let (json, text) = match &cli.cmd {
        Cmd::Rules => {
            let text = rules::text(&Config::load(&repo)?);
            (json!({"ok": true, "text": text}), text)
        }
        Cmd::Install | Cmd::Uninstall => {
            let on = matches!(cli.cmd, Cmd::Install);
            let keys = format_point_keys(REGISTER_POINTS);
            let text = if on {
                format!("aigit-bigfile：已登记到 {keys}，agent 把文件撑过上限时会提醒它")
            } else {
                format!("aigit-bigfile：已从 {keys} 撤掉登记")
            };
            let answer = set_registered_points_with_events(
                &repo.common_dir,
                NAME,
                REGISTER_POINTS,
                events::KINDS,
                on,
            )?;
            (answer, text)
        }
        Cmd::Status { summary } => {
            let summary = *summary || std::env::var_os("AIGIT_IN_PLUGIN_STATUS").is_some();
            let report = status::answer(&repo, summary)?;
            let text = if cli.global.json {
                String::new()
            } else {
                status::render(&report)
            };
            (report, text)
        }
        Cmd::Task { path } => {
            let t = task::collect(&repo, path)?;
            let text = task::render(&t);
            (t, text)
        }
        Cmd::Settings => unreachable!("上面已经答完"),
        Cmd::OnEvent => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            return events::handle(&repo, &input);
        }
    };
    cli.global.say(json, text);
    Ok(())
}
