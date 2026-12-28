//! 单机也能用系统的定时任务。每次只核对一遍就退出。
use aigit_plugin_kit::{Global, Result, git::Git, resume};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(name = "aigit resume", about = "核对并接续本仓库的后台工作")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 用系统的用户定时任务，每分钟核对一次
    Install,
    /// 撤掉定时任务
    Uninstall,
    /// 核对一次
    Run,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = run(&cli) {
        cli.global.fail("aigit-resume", &e, 1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    let git = Git::discover(&cli.global.start()?, false)?;
    let (changed, text) = match cli.action {
        Action::Run => {
            let text = if resume::tick(&git)? {
                "已核对后台工作"
            } else {
                "后台工作正在核对"
            };
            (false, text)
        }
        Action::Install => (
            resume::service::configure(&git, "resume", "run", false)?,
            "已登记每分钟核对后台工作的用户定时任务",
        ),
        Action::Uninstall => (
            resume::service::configure(&git, "resume", "run", true)?,
            "已撤掉用户定时任务",
        ),
    };
    cli.global.say(json!({"ok":true,"changed":changed}), text);
    Ok(())
}
