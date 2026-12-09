//! `aigit-upstream`：命令行入口。

use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Global, Result};
use aigit_upstream::{at, daemon, dismiss, install, land, reset, serve, status};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "aigit-upstream",
    version,
    about = "几台机器共用一个主干：在本机中心和服务器之间搬东西"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 登记到 aigit.preLand（排在最后）和 aigit.onEvent
    Install,
    /// 撤掉登记
    Uninstall,
    /// 起本机服务
    Start,
    /// 停掉本机服务
    Stop,
    /// 看本机服务、两边主干、警报、在等的请求和信箱
    Status,
    /// 清除一次性警报（cancel_late:* 或 mail:<failed|aborted|dir_gone>:<号>）
    Dismiss {
        /// 警报类型（取自 status --json 的 alarms[].kind）
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        kind: Option<String>,
        /// 清除所有可清的一次性警报
        #[arg(long)]
        all: bool,
    },
    /// 一次把本机 main、主干和已见位置对齐到上次拉回的服务器主干（用于处理 rewound / apart）
    Reset,
    /// 在服务器上：给改动所在的目录放一条 aigit 命令
    At {
        /// 改动号（可以只写前几位）
        change: String,
        /// aigit 命令的参数
        #[arg(last = true, required = true)]
        args: Vec<String>,
    },
    /// 服务器那一端：经 ssh 叫起，按行收发 JSON
    Serve {
        /// 服务器上的仓库
        repo: PathBuf,
    },
    /// 由 aigit 调用：落地前被问
    #[command(name = "pre-land")]
    PreLand,
    /// 由 aigit 调用：有事件时被告诉
    #[command(name = "on-event")]
    OnEvent,
    /// 内部命令：本机服务的主循环
    #[command(name = "_daemon", hide = true)]
    Daemon,
}

fn main() {
    let mut cli = Cli::parse();
    // aigit 叫起的和后台跑的，标准输出另有用处或者没人读。
    cli.global.json &= !matches!(
        cli.cmd,
        Some(Cmd::PreLand | Cmd::OnEvent | Cmd::Daemon | Cmd::Serve { .. })
    );
    match dispatch(&cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => cli.global.fail("aigit-upstream", &e, 1),
    }
}

fn dispatch(cli: &Cli) -> Result<i32> {
    if let Some(Cmd::Serve { repo }) = &cli.cmd {
        serve::serve(repo)?;
        return Ok(0);
    }
    let git = Git::discover(&cli.global.start()?, false)?;
    let g = &cli.global;
    match &cli.cmd {
        None => {
            let report = daemon::once(&git)?;
            let mut v = report.to_json();
            v["ok"] = json!(true);
            let text = format!(
                "同步了一次：送上去 {} 个版本、{} 个落地请求；拿下来 {} 个版本{}",
                report.sent_versions,
                report.enqueued,
                report.imported,
                if report.main_moved {
                    "，主干前进了"
                } else {
                    ""
                }
            );
            g.say(v, text);
        }
        Some(Cmd::Install) => {
            let v = install::install(&git)?;
            g.say(
                &v,
                "aigit-upstream：已设 aigit.landHere false 并登记（aigit.preLand、aigit.onEvent、aigit.status）",
            );
        }
        Some(Cmd::Uninstall) => {
            let v = install::uninstall(&git)?;
            g.say(&v, "aigit-upstream：已撤掉登记");
        }
        Some(Cmd::Start) => {
            let pid = daemon::start(&git)?;
            g.say(
                json!({"ok": true, "pid": pid}),
                format!("本机服务在跑（进程 {pid}）"),
            );
        }
        Some(Cmd::Stop) => {
            let stopped = daemon::stop(&git)?;
            let text = if stopped {
                "本机服务停了"
            } else {
                "本机服务本来就没在跑"
            };
            g.say(json!({"ok": true, "stopped": stopped}), text);
        }
        Some(Cmd::Status) => {
            let v = status::collect(&git)?;
            g.say(&v, status::render(&v));
        }
        Some(Cmd::Dismiss { kind, all }) => {
            let v = if *all {
                dismiss::dismiss_all(&git)?
            } else {
                dismiss::dismiss_one(&git, kind.as_deref().unwrap_or(""))?
            };
            g.say(&v, dismiss::render(&v));
        }
        Some(Cmd::Reset) => {
            let v = reset::reset(&git)?;
            g.say(&v, reset::render(&v));
        }
        Some(Cmd::At { change, args }) => {
            let v = at::at(&git, change, args)?;
            let text = match v["mail"].as_i64() {
                Some(id) => format!(
                    "放进了机器 {} 的信箱（第 {id} 封）",
                    v["machine"].as_str().unwrap_or("")
                ),
                None => format!("在本机的目录里跑了：{}", v["output"].as_str().unwrap_or("")),
            };
            g.say(&v, text);
        }
        Some(Cmd::PreLand) => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let input: serde_json::Value = serde_json::from_str(&input)?;
            let decision = land::pre_land(&git, &input)?;
            if let Some(line) = decision.to_json() {
                aigit_plugin_kit::out::line(line);
            }
            if matches!(decision, land::Decision::Pending { .. })
                && let Err(e) = daemon::ensure(&git)
            {
                eprintln!("aigit-upstream：本机服务起不来：{}", e.message);
            }
        }
        Some(Cmd::OnEvent) => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            daemon::on_event(&git)?;
        }
        Some(Cmd::Daemon) => {
            daemon::run(&git, &aigit_upstream::clock::SystemClock::default())?;
        }
        Some(Cmd::Serve { .. }) => unreachable!("handled above"),
    }
    Ok(0)
}
