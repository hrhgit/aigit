use aigit_plugin_kit::{Global, Result, log};
use aigit_site::Site;
use clap::{Parser, Subcommand};
use serde_json::Value;
use std::{net::SocketAddr, path::PathBuf};

#[derive(Parser)]
#[command(
    name = "aigit-site",
    version,
    about = "只读裸 Git 仓库，显示各台机器的工作记录"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 在本机前台提供工作记录页
    Serve {
        repository: PathBuf,
        #[arg(long, default_value = "127.0.0.1:7172")]
        listen: SocketAddr,
    },
    /// 整理一次工作记录
    Work { repository: PathBuf },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = run(&cli) {
        cli.global.fail("aigit-site", &e, 1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    let start = cli.global.start()?;
    match &cli.command {
        Cmd::Serve { repository, listen } => {
            let repository = start.join(repository);
            // 裸仓库没有中心，服务出的错记在仓库自己下面。
            log::about(Some(&repository), None);
            log::fallback(repository.join(log::BARE_DIR));
            Site::open(&repository)?.serve(*listen, &cli.global)
        }
        Cmd::Work { repository } => {
            let view = Site::open(&start.join(repository))?.work()?;
            cli.global.say(&*view, summary(&view));
            Ok(())
        }
    }
}

fn summary(view: &Value) -> String {
    let mut lines = vec![];
    for machine in view["machines"].as_array().into_iter().flatten() {
        let id = &machine["machine"];
        let name = machine["name"]
            .as_str()
            .unwrap_or_else(|| id.as_str().unwrap_or_default());
        let sessions = view["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["machine"] == *id);
        lines.push(name.to_owned());
        for session in sessions {
            let title = session["title"]
                .as_str()
                .unwrap_or_else(|| session["session"].as_str().unwrap_or_default());
            let count = session["turns"].as_array().map_or(0, Vec::len);
            let changes = session["changes"].as_array().map_or(0, Vec::len);
            lines.push(format!("  {title}  {count} 次请求，{changes} 个改动"));
        }
    }
    for error in view["errors"].as_array().into_iter().flatten() {
        lines.push(format!("{}：{}", error["machine"], error["message"]));
    }
    if lines.is_empty() {
        return "还没有工作记录".into();
    }
    lines.join("\n")
}
