//! 自托管裸仓库的接入和收件钩子，直接由 git-receive-pack 调用。
mod gate;
mod identity;
mod setup;

use aigit_plugin_kit::{Global, Result, err, log, platform};
use clap::{Parser, Subcommand};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "aigit-server",
    version,
    about = "管理自托管 Git 远端上的主干检查和推送身份"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 创建或接入裸仓库，安装 pre-receive。重跑时按本次参数更新
    Setup {
        repository: PathBuf,
        #[arg(long, default_value = "main")]
        main: String,
        /// 启用传输层身份核对
        #[arg(long, conflicts_with = "remove")]
        identity: bool,
        /// 主干检查程序，可重复指定。通过标准输入输出交换 v1 JSON
        #[arg(long, conflicts_with = "remove")]
        check: Vec<PathBuf>,
        #[arg(long, short = 'n')]
        dry_run: bool,
        /// 撤掉托管的钩子，保留仓库和提交
        #[arg(long)]
        remove: bool,
    },
    /// 作为 SSH 强制命令运行，机器号、姓名和邮箱由服务器上的密钥登记指定
    Serve {
        repository: PathBuf,
        #[arg(long)]
        machine: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        email: String,
    },
    #[command(hide = true)]
    PreReceive { policy: String },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["pre-receive", "serve"]);
    if let Err(e) = dispatch(&cli) {
        if matches!(cli.command, Cmd::PreReceive { .. }) {
            log::failed(&e);
            let rejection = json!({"protocol":1,"error":e.code,"message":e.message});
            eprintln!("AIGIT-REJECT {rejection}");
            std::process::exit(1);
        }
        cli.global.fail("aigit-server", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let start = cli.global.start()?;
    // 裸仓库没有中心，收推送和接连接时出的错记在仓库自己下面。
    let bare = match &cli.command {
        Cmd::PreReceive { .. } => Some(start.clone()),
        Cmd::Serve { repository, .. } => Some(start.join(repository)),
        _ => None,
    };
    if let Some(bare) = bare {
        log::about(Some(&bare), None);
        log::fallback(bare.join(log::BARE_DIR));
    }
    match &cli.command {
        Cmd::Setup {
            repository,
            main,
            identity,
            check,
            dry_run,
            remove,
        } => {
            let checks = check.iter().map(|p| start.join(p)).collect();
            let policy = gate::Policy {
                protocol: 1,
                branch: main.clone(),
                identity: *identity,
                checks,
            };
            let result = setup::configure(&start.join(repository), policy, *dry_run, *remove)?;
            let act = if *dry_run { "将" } else { "已" };
            let step = if *remove {
                "撤掉接收钩子"
            } else {
                "登记主干检查"
            };
            cli.global.say(
                result,
                format!(
                    "aigit-server：{act}{step}，仓库 {}，主干 {main}",
                    repository.display()
                ),
            );
            Ok(())
        }
        Cmd::PreReceive { policy } => gate::check(serde_json::from_str(policy)?),
        Cmd::Serve {
            repository,
            machine,
            name,
            email,
        } => serve(&start.join(repository), machine, name, email),
    }
}

/// SSH 指定的命令只选择服务。进程参数里的仓库和身份始终取自服务器端的登记。
fn serve(repo: &Path, machine: &str, name: &str, email: &str) -> Result<()> {
    let original = std::env::var("SSH_ORIGINAL_COMMAND").unwrap_or_default();
    let service = original.split_ascii_whitespace().next();
    let mut command = match service {
        Some("git-receive-pack" | "git-upload-pack") => {
            let mut cmd = Command::new(platform::git_program());
            cmd.arg(if service == Some("git-receive-pack") {
                "receive-pack"
            } else {
                "upload-pack"
            });
            cmd
        }
        Some("aigit-multi") if original.starts_with("aigit-multi wait ") => {
            return aigit_multi_kit::notify::serve(repo, false, true);
        }
        _ => return err("usage", "此密钥只用于指定仓库的 Git 传输和变化通知"),
    };
    let exit = command
        .arg(repo)
        .env("AIGIT_PUSH_MACHINE", machine)
        .env("AIGIT_PUSH_NAME", name)
        .env("AIGIT_PUSH_EMAIL", email)
        .status()?;
    if !exit.success() {
        return err("transport", format!("Git 传输结束，退出状态 {exit}"));
    }
    Ok(())
}
