//! `aigit-web`：网页总览的命令行。

use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::format_point_keys;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::settings::{self, Setting};
use aigit_web::{NAME, REGISTER_POINTS, Result, server};
use clap::{Parser, Subcommand};
use serde_json::Value;

fn install_about() -> String {
    format!(
        "登记到 {}（不自动起服务）",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!(
        "停掉服务（如果在跑）并从 {} 撤掉登记",
        format_point_keys(REGISTER_POINTS)
    )
}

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
    #[command(about = install_about())]
    Install,
    #[command(about = uninstall_about())]
    Uninstall,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 在后台起服务（每个仓库一个）
    Start,
    /// 停掉服务
    Stop,
    /// 服务在不在跑、地址、连着几个页面
    Status,
    #[command(name = "_tick", hide = true)]
    Tick,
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
    if let Cmd::Settings = cli.cmd {
        let all = [Setting::enabled(
            NAME,
            true,
            "网页总览，用 aigit web start 打开",
        )];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let start = cli.global.start()?;
    let git = Git::discover(&start, false)?;
    let (said, text) = match &cli.cmd {
        Cmd::Settings => unreachable!("上面已经答完"),
        Cmd::Install => {
            let r = server::install(&git, &start)?;
            let keys = format_point_keys(REGISTER_POINTS);
            let text = match r["changed"] == true {
                true => {
                    format!("aigit-web：已登记到 {keys}（需要看网页总览时运行 aigit web start）")
                }
                false => format!("aigit-web：已经登记在 {keys}"),
            };
            (r, text)
        }
        Cmd::Uninstall => {
            let r = server::uninstall(&git)?;
            let keys = format_point_keys(REGISTER_POINTS);
            let text = match (r["stopped"] == true, r["changed"] == true) {
                (true, _) => format!("aigit-web：已停掉服务并从 {keys} 撤掉登记"),
                (false, true) => format!("aigit-web：已从 {keys} 撤掉登记"),
                (false, false) => format!("aigit-web：本来就没有登记在 {keys}"),
            };
            (r, text)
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
        Cmd::Tick => return server::tick(&git, &start),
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
    if r["installed"] != true
        && let Some(reg) =
            aigit_plugin_kit::aigit::format_registration_from_json(&r["registration"])
    {
        lines.push(format!("  登记：{reg}"));
    }
    for a in r["alarms"].as_array().into_iter().flatten() {
        lines.push(format!("  [警报] {}", s(&a["text"])));
    }
    lines.join("\n")
}
