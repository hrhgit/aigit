//! `aigit-upstream`：命令行入口。

use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Global, Result};
use aigit_upstream::{
    at, config::Config, daemon, dismiss, install, land, machine_cmd, mail, mail_cmd, reset, serve,
    status,
};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::io::Read;
use std::path::PathBuf;

/// 标准输出另有用处或没人读的子命令（只写这一处，供 kit CLI 解析和主分发共用）。
const NO_JSON_SUBCMDS: &[&str] = &["pre-land", "on-event", "_daemon", "serve"];

fn dismiss_about() -> String {
    format!(
        "清除一次性警报（{}）",
        aigit_upstream::alarms::dismissible_summary()
    )
}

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
    #[command(about = install::install_about())]
    Install {
        /// 服务器端登记：只登记到 aigit.status，不设 aigit.landHere false 也不拦本机落地
        #[arg(long)]
        server: bool,
    },
    #[command(about = install::uninstall_about())]
    Uninstall,
    /// 起本机服务
    Start,
    /// 停掉本机服务
    Stop,
    /// 看本机服务、两边主干、警报、在等的请求和信箱
    Status,
    #[command(about = dismiss_about())]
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
        /// 改动号（可以只写前几位；与 `--input-json` 互斥）
        #[arg(required_unless_present = "input_json")]
        change: Option<String>,
        /// 把标准输入原样透传给目标目录里运行的 aigit 命令（如 agent tell --paths-from -）
        #[arg(long)]
        stdin: bool,
        /// 从标准输入读取 JSON 对象（`{"change","args","stdin","meta","machine","dir"}`，供插件库结构化调用）
        #[arg(long, conflicts_with_all = ["change", "stdin", "args"])]
        input_json: bool,
        /// aigit 命令的参数
        #[arg(last = true, required_unless_present = "input_json")]
        args: Vec<String>,
    },
    /// 在服务器上：查信箱里的信（回执终态与列表）
    Mail {
        #[command(subcommand)]
        cmd: MailCmd,
    },
    /// 在服务器上：管理已接入的客户端机器（列机器、注销退役/重建机器）
    Machine {
        #[command(subcommand)]
        cmd: MachineCmd,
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

#[derive(Subcommand)]
enum MailCmd {
    /// 按信件号查看一封信的完整状态（含 state、dismissed 与结果说明）
    Show {
        /// 信件号
        id: i64,
    },
    /// 列出信箱里的信（默认只列未完成且未清除的，--all 含已完成与已清除）
    Ls {
        /// 包括已完成（done）和已清除警报（dismissed）的信
        #[arg(long)]
        all: bool,
        /// 只看指定状态（new / taken / done / failed / aborted / dir_gone）
        #[arg(long)]
        state: Option<String>,
        /// 按目标机器号前缀过滤
        #[arg(long)]
        machine: Option<String>,
        /// 按改动号前缀过滤
        #[arg(long)]
        change: Option<String>,
        /// 最多列出多少条
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Subcommand)]
enum MachineCmd {
    /// 列出已接入的客户端机器
    Ls,
    /// 注销一台退役或已重建的机器（清掉其掉线与分叉警报）
    Forget {
        /// 机器号或唯一前缀
        prefix: String,
    },
}

impl Cmd {
    fn subcmd_name(&self) -> &'static str {
        match self {
            Cmd::Install { .. } => "install",
            Cmd::Uninstall => "uninstall",
            Cmd::Start => "start",
            Cmd::Stop => "stop",
            Cmd::Status => "status",
            Cmd::Dismiss { .. } => "dismiss",
            Cmd::Reset => "reset",
            Cmd::At { .. } => "at",
            Cmd::Mail { .. } => "mail",
            Cmd::Machine { .. } => "machine",
            Cmd::Serve { .. } => "serve",
            Cmd::PreLand => "pre-land",
            Cmd::OnEvent => "on-event",
            Cmd::Daemon => "_daemon",
        }
    }
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let mut cli: Cli = aigit_plugin_kit::cli::parse(NO_JSON_SUBCMDS);
    // aigit 叫起的和后台跑的，标准输出另有用处或者没人读。
    cli.global.json &= !cli
        .cmd
        .as_ref()
        .is_some_and(|c| NO_JSON_SUBCMDS.contains(&c.subcmd_name()));
    match dispatch(&cli) {
        Ok(code) => std::process::exit(code),
        Err(e) if matches!(cli.cmd, Some(Cmd::PreLand)) => {
            // `pre-land` 失败时内核会冠上插件名，这里不重复写 `aigit-upstream：`。
            eprintln!("{}", e.message);
            std::process::exit(1);
        }
        Err(e) => cli.global.fail("aigit-upstream", &e, 1),
    }
}

fn dispatch(cli: &Cli) -> Result<i32> {
    if let Some(Cmd::Serve { repo }) = &cli.cmd {
        serve::serve(repo)?;
        return Ok(0);
    }
    let keep_env = matches!(cli.cmd, Some(Cmd::PreLand));
    let git = Git::discover(&cli.global.start()?, keep_env)?;
    let g = &cli.global;
    match &cli.cmd {
        None => {
            let cfg = Config::load(&git)?;
            let report = daemon::once_with_config(&git, &cfg)?;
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
        Some(Cmd::Install { server }) => {
            let v = if *server {
                install::install_server(&git)?
            } else {
                install::install(&git)?
            };
            g.say(&v, install::render_install(&v));
        }
        Some(Cmd::Uninstall) => {
            let v = install::uninstall(&git)?;
            g.say(&v, install::render_uninstall(&v));
        }
        Some(Cmd::Start) => {
            let cfg = Config::load(&git)?;
            let pid = daemon::start_with_config(&git, &cfg)?;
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
            let cfg = Config::load(&git)?;
            let v = status::collect_with_config(&git, &cfg)?;
            g.say(&v, status::render(&v));
        }
        Some(Cmd::Dismiss { kind, all }) => {
            let cfg = Config::load(&git)?;
            let v = if *all {
                dismiss::dismiss_all_with_config(&git, &cfg)?
            } else {
                dismiss::dismiss_one_with_config(&git, &cfg, kind.as_deref().unwrap_or(""))?
            };
            g.say(&v, dismiss::render(&v));
        }
        Some(Cmd::Reset) => {
            let cfg = Config::load(&git)?;
            let v = reset::reset_with_config(&git, &cfg)?;
            g.say(&v, reset::render(&v));
        }
        Some(Cmd::At {
            change,
            stdin,
            input_json,
            args,
        }) => {
            let cfg = Config::load(&git)?;
            let v = if *input_json {
                let raw = read_at_stdin()?;
                at::at_json_input_with_config(&git, &cfg, &raw)?
            } else {
                let input = if *stdin { Some(read_at_stdin()?) } else { None };
                let chg = change.as_deref().unwrap_or("");
                at::at_stdin_with_config(&git, &cfg, chg, args, input.as_deref())?
            };
            if v["ok"] != true {
                if g.json {
                    aigit_plugin_kit::out::line(&v);
                } else {
                    eprintln!(
                        "aigit-upstream：{}",
                        v["message"].as_str().unwrap_or("命令执行失败")
                    );
                }
                let code = v["data"]["code"]
                    .as_i64()
                    .filter(|c| *c > 0 && *c <= 255)
                    .unwrap_or(1) as i32;
                return Ok(code);
            }
            let text = match v["id"].as_i64().or_else(|| v["mail"].as_i64()) {
                Some(id) => format!(
                    "放进了机器 {} 的信箱（第 {id} 封）",
                    v["machine"].as_str().unwrap_or("")
                ),
                None => format!("在本机的目录里跑了：{}", v["output"].as_str().unwrap_or("")),
            };
            g.say(&v, text);
        }
        Some(Cmd::Mail { cmd }) => {
            let cfg = Config::load(&git)?;
            match cmd {
                MailCmd::Show { id } => {
                    let v = mail_cmd::show_with_config(&git, &cfg, *id)?;
                    g.say(&v, mail_cmd::render_show(&v));
                }
                MailCmd::Ls {
                    all,
                    state,
                    machine,
                    change,
                    limit,
                } => {
                    let filter = mail::MailFilter {
                        all: *all,
                        state: state.clone(),
                        machine: machine.clone(),
                        change: change.clone(),
                        limit: *limit,
                    };
                    let v = mail_cmd::ls_with_config(&git, &cfg, &filter)?;
                    g.say(&v, mail_cmd::render_ls(&v));
                }
            }
        }
        Some(Cmd::Machine { cmd }) => {
            let cfg = Config::load(&git)?;
            match cmd {
                MachineCmd::Ls => {
                    let v = machine_cmd::ls_with_config(&git, &cfg)?;
                    g.say(&v, machine_cmd::render_ls(&v));
                }
                MachineCmd::Forget { prefix } => {
                    let v = machine_cmd::forget_with_config(&git, &cfg, prefix)?;
                    g.say(&v, machine_cmd::render_forget(&v));
                }
            }
        }
        Some(Cmd::PreLand) => {
            let cfg = Config::load(&git)?;
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            let input: serde_json::Value = serde_json::from_str(&input)?;
            let decision = land::pre_land_with_config(&git, &cfg, &input)?;
            if let Some(line) = decision.to_json() {
                aigit_plugin_kit::out::line(line);
            }
            if matches!(decision, land::Decision::Pending { .. })
                && let Err(e) = daemon::ensure_with_config(&git, &cfg)
            {
                eprintln!("aigit-upstream：本机服务起不来：{}", e.message);
            }
        }
        Some(Cmd::OnEvent) => {
            let cfg = Config::load(&git)?;
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            daemon::on_event_with_config(&git, &cfg)?;
        }
        Some(Cmd::Daemon) => {
            daemon::run(&git, &aigit_upstream::clock::SystemClock::default())?;
        }
        Some(Cmd::Serve { .. }) => unreachable!("handled above"),
    }
    Ok(0)
}

fn read_at_stdin() -> Result<String> {
    let mut buf = Vec::new();
    let limit = (at::MAX_STDIN_BYTES + 1) as u64;
    std::io::stdin().take(limit).read_to_end(&mut buf)?;
    if buf.len() > at::MAX_STDIN_BYTES {
        return aigit_upstream::err(
            "usage",
            format!("标准输入超过上限（{} 字节）", at::MAX_STDIN_BYTES),
        );
    }
    String::from_utf8(buf)
        .map_err(|_| aigit_upstream::Error::new("usage", "标准输入不是合法的 UTF-8 文本"))
}
