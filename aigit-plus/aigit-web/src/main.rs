//! `aigit-web`：网页总览的命令行。

use aigit_plugin_kit::Global;
use aigit_plugin_kit::git::Git;
use aigit_web::{Result, server};
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::io::Read;

#[derive(Parser)]
#[command(
    name = "aigit-web",
    version,
    about = "网页总览：整个仓库的情况摆在一页上，有变化马上推给页面"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 在后台起服务（每个仓库一个），并登记到 aigit.onEvent
    Start,
    /// 停掉服务
    Stop,
    /// 服务在不在跑、地址、连着几个页面
    Status,
    /// 登记到 aigit.onEvent：有事件时告诉在跑的服务
    Install,
    /// 从 aigit.onEvent 撤掉登记
    Uninstall,
    /// 由 aigit 调用：有新事件，告诉在跑的服务
    #[command(name = "on-event")]
    OnEvent,
    /// 内部命令：服务本身
    #[command(name = "_serve", hide = true)]
    Serve {
        #[arg(long, default_value = "")]
        nonce: String,
    },
}

fn main() {
    let mut cli = Cli::parse();
    // 后台跑的命令出错只写到标准错误，没人读它的标准输出。
    cli.global.json &= !matches!(cli.cmd, Cmd::OnEvent | Cmd::Serve { .. });
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-web", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let start = cli.global.start()?;
    let git = Git::discover(&start, false)?;
    let (said, text) = match &cli.cmd {
        Cmd::Start => {
            let r = server::start(&git, &start)?;
            let text = match r["started"] == true {
                true => format!("aigit-web：起来了，打开 {}", s(&r["url"])),
                false => format!("aigit-web：已经在跑，打开 {}", s(&r["url"])),
            };
            (r, text)
        }
        Cmd::Stop => {
            let r = server::stop(&git)?;
            let text = match r["stopped"] == true {
                true => "aigit-web：停了",
                false => "aigit-web：本来就没在跑",
            };
            (r, text.to_string())
        }
        Cmd::Status => {
            let r = server::status(&git)?;
            let text = status_text(&r);
            (r, text)
        }
        Cmd::Install | Cmd::Uninstall => {
            let install = matches!(cli.cmd, Cmd::Install);
            let r = git.set_on_event(aigit_web::NAME, install)?;
            let text = match (install, r["changed"] == true) {
                (true, false) => "aigit-web：已经登记在 aigit.onEvent",
                (true, true) => "aigit-web：已登记到 aigit.onEvent，有事件时会告诉在跑的服务",
                (false, _) => "aigit-web：已从 aigit.onEvent 撤掉登记",
            };
            (r, text.to_string())
        }
        Cmd::OnEvent => {
            let mut input = Vec::new();
            std::io::stdin().read_to_end(&mut input)?;
            return server::poke(&git);
        }
        Cmd::Serve { nonce } => return server::serve(&git, &start, nonce),
    };
    cli.global.say(said, text);
    Ok(())
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

fn status_text(r: &Value) -> String {
    let mut lines = vec![];
    if r["running"] == true && r["starting"] == true {
        lines.push(format!("aigit-web：正在启动（进程 {}）", r["pid"]));
    } else if r["running"] == true {
        lines.push(format!(
            "aigit-web：在跑，{}（进程 {}）",
            s(&r["url"]),
            r["pid"]
        ));
        if !r["clients"].is_null() {
            lines.push(format!(
                "  连着 {} 个页面，推到第 {} 个事件",
                r["clients"], r["seq"]
            ));
        }
    } else {
        lines.push("aigit-web：没在跑（aigit web start 起一个）".to_string());
    }
    if r["installed"] != true {
        lines.push("  没登记在 aigit.onEvent（aigit web install）".to_string());
    }
    for a in r["alarms"].as_array().into_iter().flatten() {
        lines.push(format!("  [警报] {}", s(&a["text"])));
    }
    lines.join("\n")
}
