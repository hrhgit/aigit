//! CLI entry point for `aigit-test`.

use aigit_test::config::Config;
use aigit_test::engine::RunReport;
use aigit_test::git::{Repo, short_id};
use aigit_test::{Result, status, worker};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "aigit-test",
    version,
    about = "落地之后在主干上跑测试，坏了二分找出是哪次落地"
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
    /// 登记到 aigit.onEvent，落地后自动在后台测主干
    Install,
    /// 从 aigit.onEvent 撤掉登记
    Uninstall,
    /// 查看测试状态、待测落地、已知失败和警报
    Status,
    /// 前台立刻测一次最新主干
    Run {
        /// 忽略 aigit-test.mode，强制整套跑
        #[arg(long)]
        all: bool,
    },
    /// 由 aigit 调用：收到事件后唤醒后台测试进程并马上退出
    #[command(name = "on-event")]
    OnEvent,
    /// 内部命令：后台测试循环
    #[command(name = "_worker", hide = true)]
    Worker,
}

fn main() {
    let cli = Cli::parse();
    let as_json = cli.json;
    let is_bg = matches!(cli.cmd, Cmd::OnEvent | Cmd::Worker);

    let res = dispatch(cli);
    match res {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            if as_json && !is_bg {
                println!("{}", e.to_json());
            } else {
                eprintln!("aigit-test: {}", e.message);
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
            let already = Config::is_installed(&repo)?;
            if !already {
                repo.config_add("aigit.onEvent", "test")?;
            }
            if cli.json {
                println!(
                    "{}",
                    json!({"ok": true, "installed": true, "already": already})
                );
            } else if already {
                println!("aigit-test：已经登记在 aigit.onEvent");
            } else {
                println!("aigit-test：已登记到 aigit.onEvent，落地后会在后台自动测试主干");
            }
            Ok(0)
        }
        Cmd::Uninstall => {
            repo.config_unset_all("aigit.onEvent", "^test$")?;
            if cli.json {
                println!("{}", json!({"ok": true, "installed": false}));
            } else {
                println!("aigit-test：已从 aigit.onEvent 撤掉登记");
            }
            Ok(0)
        }
        Cmd::Status => {
            let report = status::collect(&repo)?;
            if cli.json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                println!("{}", status::render_text(&report));
            }
            Ok(0)
        }
        Cmd::Run { all } => {
            let report = worker::run_foreground(&repo, all)?;
            if cli.json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                println!("{}", render_run_text(&report));
            }
            Ok(0)
        }
        Cmd::OnEvent => {
            worker::handle_on_event(&repo)?;
            Ok(0)
        }
        Cmd::Worker => {
            worker::run_worker(&repo)?;
            Ok(0)
        }
    }
}

fn render_run_text(r: &RunReport) -> String {
    if r.skipped {
        return format!(
            "aigit-test：{}",
            r.notice.as_deref().unwrap_or("未运行测试")
        );
    }
    let commit = r.commit.as_deref().map(short_id).unwrap_or("无");
    let head = if r.passed {
        format!("aigit-test：主干 {commit} 测试通过")
    } else {
        format!("aigit-test：主干 {commit} 测试失败")
    };
    if r.units.is_empty() {
        return format!("{head}（自上次测试以来无相关改动）");
    }
    let mut lines = vec![head];
    for u in &r.units {
        let mut line = format!("  - {}：{}", u.block, u.state);
        if u.cached {
            line.push_str("（复用结果）");
        }
        if u.timed_out {
            line.push_str("（超时）");
        }
        if let Some(c) = &u.culprit {
            line.push_str(&format!("，源自 {}", short_id(c)));
        }
        lines.push(line);
    }
    lines.join("\n")
}
