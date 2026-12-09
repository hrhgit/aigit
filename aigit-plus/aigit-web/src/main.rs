//! `aigit-web`：网页总览的命令行。

use aigit_plugin_kit::Global;
use aigit_plugin_kit::git::Git;
use aigit_web::{Result, server};
use clap::{Parser, Subcommand};
use serde_json::Value;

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
    /// 登记到 aigit.status（不自动起服务）
    Install,
    /// 停掉服务（如果在跑）并从 aigit.status 撤掉登记
    Uninstall,
    /// 在后台起服务（每个仓库一个）
    Start,
    /// 停掉服务
    Stop,
    /// 服务在不在跑、地址、连着几个页面
    Status,
    /// 内部命令：服务本身
    #[command(name = "_serve", hide = true)]
    Serve {
        #[arg(long, default_value = "")]
        nonce: String,
    },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let mut cli = Cli::parse();
    // 后台跑的命令出错只写到标准错误，没人读它的标准输出。
    cli.global.json &= !matches!(cli.cmd, Cmd::Serve { .. });
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-web", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let start = cli.global.start()?;
    let git = Git::discover(&start, false)?;
    let (said, text) = match &cli.cmd {
        Cmd::Install => {
            let r = server::install(&git)?;
            let text = match r["changed"] == true {
                true => "aigit-web：已登记到 aigit.status（需要看网页总览时运行 aigit web start）",
                false => "aigit-web：已经登记在 aigit.status",
            };
            (r, text.to_string())
        }
        Cmd::Uninstall => {
            let r = server::uninstall(&git)?;
            let text = match (r["stopped"] == true, r["changed"] == true) {
                (true, _) => "aigit-web：已停掉服务并从 aigit.status 撤掉登记",
                (false, true) => "aigit-web：已从 aigit.status 撤掉登记",
                (false, false) => "aigit-web：本来就没有登记在 aigit.status",
            };
            (r, text.to_string())
        }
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
    for a in r["alarms"].as_array().into_iter().flatten() {
        lines.push(format!("  [警报] {}", s(&a["text"])));
    }
    lines.join("\n")
}
