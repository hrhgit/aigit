//! `aigit-disk`：把工作目录里能还的空间还回去（看占用、清没人用的缓存）。

use aigit_disk::{
    NAME, REGISTER_POINTS, Repo, Result, SUBSCRIBED_EVENTS,
    config::Config,
    du, events, now, state, status,
    sweep::{self, SweepOptions},
};
use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::{format_point_keys, set_registered_points_with_events};
use clap::{Parser, Subcommand};
use std::io::Read;
use std::path::PathBuf;

fn install_about() -> String {
    format!(
        "登记到 {}，开启自动清缓存和状态汇报",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!("从 {} 撤掉登记", format_point_keys(REGISTER_POINTS))
}

#[derive(Parser)]
#[command(
    name = "aigit-disk",
    version,
    about = "把工作目录里能还的空间还回去：看占用、清没人用的缓存"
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
    /// 查看各工作目录、缓存与中心数据目录的占用
    Du,
    /// 清理没人用的缓存
    Clean {
        /// 预演，不实际删除、不拿锁、不写状态
        #[arg(short = 'n', long = "dry-run")]
        dry_run: bool,
        /// 不等 idle，此刻没人在用的都清
        #[arg(long)]
        now: bool,
        /// 只清指定工作目录里的缓存（别的照量、照报）
        dirs: Vec<PathBuf>,
    },
    /// 只读查看上一圈结果、剩余空间和警报（不扫目录）
    Status,
    /// 由 aigit 调用：标准输入一行一个事件
    #[command(name = "on-event")]
    OnEvent,
    /// 内部命令：由 on-event 脱开拉起执行一圈自动清理
    #[command(hide = true)]
    Sweep,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-disk", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let start = cli.global.start()?;
    let repo = Repo::discover(&start)?;

    match &cli.cmd {
        Cmd::Install | Cmd::Uninstall => {
            let on = matches!(cli.cmd, Cmd::Install);
            let keys = format_point_keys(REGISTER_POINTS);
            let res = set_registered_points_with_events(
                &repo.common_dir,
                NAME,
                REGISTER_POINTS,
                SUBSCRIBED_EVENTS,
                on,
            )?;
            let text = if on {
                format!("aigit-disk：已登记到 {keys}，将在后台自动清理没人用的缓存")
            } else {
                format!("aigit-disk：已从 {keys} 撤掉登记")
            };
            cli.global.say(res, text);
        }
        Cmd::Du => {
            let report = du::collect(&repo)?;
            let text = du::render(&report);
            cli.global.say(report, text);
        }
        Cmd::Clean { dry_run, now, dirs } => {
            let cfg = Config::load(&repo)?;
            let resolved_dirs: Vec<PathBuf> = dirs
                .iter()
                .map(|d| {
                    if d.is_absolute() {
                        d.clone()
                    } else {
                        start.join(d)
                    }
                })
                .collect();
            let outcome = sweep::run(
                &repo,
                &cfg,
                &SweepOptions {
                    dry_run: *dry_run,
                    now_mode: *now,
                    manual: true,
                    filter_dirs: resolved_dirs,
                },
            )?;
            cli.global.say(outcome.to_json(), outcome.render_text());
        }
        Cmd::Status => {
            let report = status::collect(&repo)?;
            let text = status::render(&report);
            cli.global.say(report, text);
        }
        Cmd::OnEvent => {
            let mut sink = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut sink);
            events::handle(&repo)?;
        }
        Cmd::Sweep => {
            let started_at = now();
            let res = Config::load(&repo).and_then(|cfg| {
                sweep::run(
                    &repo,
                    &cfg,
                    &SweepOptions {
                        dry_run: false,
                        now_mode: false,
                        manual: false,
                        filter_dirs: Vec::new(),
                    },
                )
            });
            if let Err(e) = res {
                let _ = state::record_round_failure(&repo.state_path(), &e.message, started_at);
                return Err(e);
            }
        }
    }
    Ok(())
}
