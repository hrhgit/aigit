//! `aigit-bigfile`：大文件和热点文件。

use aigit_bigfile::git::Repo;
use aigit_bigfile::{Result, config::Config, events, rules, status, task};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;

/// 本插件在 `aigit.onEvent` 里的名字。
const NAME: &str = "bigfile";

#[derive(Parser)]
#[command(
    name = "aigit-bigfile",
    version,
    about = "大文件和热点文件：给规范、提醒 agent、列热点、出拆分任务"
)]
struct Cli {
    /// 在这个目录里运行
    #[arg(short = 'C', global = true, value_name = "目录")]
    dir: Option<PathBuf>,

    /// 输出 JSON
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 打印给 agent 看的规范，数字按配置的上限填
    Rules,
    /// 登记到 aigit.onEvent，开始提醒和数热度
    Install,
    /// 从 aigit.onEvent 撤掉登记
    Uninstall,
    /// 热点文件、现在适不适合拆、没交出去的话
    Status,
    /// 打印一个文件的拆分任务
    Task {
        /// 仓库里的路径
        path: String,
    },
    /// 由 aigit 调用：标准输入一行一个事件
    #[command(name = "on-event")]
    OnEvent,
}

fn main() {
    let cli = Cli::parse();
    let as_json = cli.json;
    match dispatch(cli) {
        Ok(()) => {}
        Err(e) => {
            if as_json {
                println!("{}", e.to_json());
            } else {
                eprintln!("aigit-bigfile：{}", e.message);
            }
            std::process::exit(1);
        }
    }
}

fn dispatch(cli: Cli) -> Result<()> {
    let start = match &cli.dir {
        Some(d) => d.clone(),
        None => std::env::current_dir()?,
    };
    let repo = Repo::discover(&start)?;
    match cli.cmd {
        Cmd::Rules => {
            let text = rules::text(&Config::load(&repo)?);
            if cli.json {
                println!("{}", json!({"ok": true, "text": text}));
            } else {
                println!("{text}");
            }
        }
        Cmd::Install | Cmd::Uninstall => {
            let on = matches!(cli.cmd, Cmd::Install);
            let listed = status::installed(&repo)?;
            let changed = on != listed;
            if changed && on {
                repo.ok(&["config", "--add", "aigit.onEvent", NAME])?;
            } else if changed {
                repo.ok(&[
                    "config",
                    "--unset-all",
                    "aigit.onEvent",
                    &format!("^{NAME}$"),
                ])?;
            }
            if cli.json {
                println!(
                    "{}",
                    json!({"ok": true, "installed": on, "changed": changed})
                );
            } else if on {
                println!("aigit-bigfile：已登记到 aigit.onEvent，agent 把文件撑过上限时会提醒它");
            } else {
                println!("aigit-bigfile：已从 aigit.onEvent 撤掉登记");
            }
        }
        Cmd::Status => {
            let report = status::collect(&repo)?;
            if cli.json {
                println!("{report}");
            } else {
                println!("{}", status::render(&report));
            }
        }
        Cmd::Task { path } => {
            let t = task::collect(&repo, &path)?;
            if cli.json {
                println!("{t}");
            } else {
                println!("{}", task::render(&t));
            }
        }
        Cmd::OnEvent => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            events::handle(&repo, &input)?;
        }
    }
    Ok(())
}
