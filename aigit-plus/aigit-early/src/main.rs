//! `aigit-early` 的命令行。

use aigit_early::git::Repo;
use aigit_early::{Result, check, report};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "aigit-early",
    version,
    about = "提前发现不碰同一个文件的冲突（名字暂定）：先只记录"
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
    /// 登记到 aigit.onEvent：有新版本、主干动了就检查一遍
    Install,
    /// 从 aigit.onEvent 撤掉登记
    Uninstall,
    /// 看记下的命中，和落地之后测试真坏的情况对照
    Status,
    /// 现在就检查一遍
    Check,
    /// 由 aigit 调用：收到事件后检查一遍
    #[command(name = "on-event")]
    OnEvent,
}

fn main() {
    let cli = Cli::parse();
    let as_json = cli.json;
    match dispatch(cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            if as_json {
                println!("{}", e.to_json());
            } else {
                eprintln!("aigit-early：{}", e.message);
            }
            std::process::exit(1);
        }
    }
}

fn dispatch(cli: Cli) -> Result<i32> {
    let start = match &cli.dir {
        Some(d) => d.clone(),
        None => std::env::current_dir()?,
    };
    let repo = Repo::discover(&start)?;
    match cli.cmd {
        Cmd::Install => {
            let already = report::is_installed(&repo)?;
            if !already {
                repo.config_add("aigit.onEvent", "early")?;
            }
            if cli.json {
                println!(
                    "{}",
                    json!({"ok": true, "installed": true, "already": already})
                );
            } else {
                println!(
                    "aigit-early：已登记。有新版本、主干动了就检查一遍，命中记在 aigit early status 里"
                );
            }
        }
        Cmd::Uninstall => {
            repo.config_unset_all("aigit.onEvent", "^early$")?;
            if cli.json {
                println!("{}", json!({"ok": true, "installed": false}));
            } else {
                println!("aigit-early：已撤掉登记");
            }
        }
        Cmd::Status => {
            let s = report::collect(&repo)?;
            if cli.json {
                println!("{}", serde_json::to_string(&s)?);
            } else {
                println!("{}", report::render_text(&s));
            }
        }
        Cmd::Check => {
            let r = check::run(&repo)?;
            if cli.json {
                println!("{}", serde_json::to_string(&r)?);
            } else {
                println!(
                    "aigit-early：查了 {} 个改动，命中还在 {} 条，新的 {} 条",
                    r.changes, r.active, r.new
                );
            }
        }
        Cmd::OnEvent => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            // 事件只当成“该去看看了”：有关心的种类就按现在的情况整个查一遍。
            let wanted = input.lines().any(|l| {
                serde_json::from_str::<serde_json::Value>(l).is_ok_and(|v| {
                    v["kind"]
                        .as_str()
                        .is_some_and(|k| check::TRIGGERS.contains(&k))
                })
            });
            if wanted {
                check::run(&repo)?;
            }
        }
    }
    Ok(0)
}
