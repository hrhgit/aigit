//! `aigit-disk`：把工作目录里能还的空间还回去（看占用、清旧缓存）。

use aigit_disk::{
    NAME, REGISTER_POINTS, Repo, Result, SUBSCRIBED_EVENTS,
    config::{Config, parse_prune_expire},
    du, events,
    prune::{self, PruneOptions},
    status,
    sweep::{self, SweepOptions},
};
use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::{format_point_keys, set_registered_points_with_events};
use aigit_plugin_kit::settings::{self, Setting};
use clap::{Parser, Subcommand};
use std::io::Read;
use std::path::PathBuf;

fn install_about() -> String {
    format!(
        "登记到 {}、aigit.daemon.disk，开启自动清缓存和状态汇报",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!(
        "从 {}、aigit.daemon.disk 撤掉登记",
        format_point_keys(REGISTER_POINTS)
    )
}

#[derive(Parser)]
#[command(
    name = "aigit-disk",
    version,
    about = "把工作目录里能还的空间还回去：看占用、清旧缓存、回收做完的工作目录"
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
    /// 查看各工作目录、缓存与中心数据目录的占用
    Du,
    /// 核对整仓增量计量与完整扫描，写对账记录，不清理缓存
    #[cfg(target_os = "macos")]
    Compare {
        /// 放弃复用，核对一致后再替换原有记录
        #[arg(long)]
        rebuild: bool,
    },
    /// 清理旧缓存
    Clean {
        /// 预演，不实际删除、不拿锁、不写状态
        #[arg(short = 'n', long = "dry-run")]
        dry_run: bool,
        /// 不看剩余空间和写入时间，没被 aigit hold 占着的都清
        #[arg(long)]
        now: bool,
        /// 只清指定工作目录里的缓存（别的照量、照报）
        dirs: Vec<PathBuf>,
    },
    /// 回收做完、内容已全在主干里的整个工作目录（只手动，保留分支）
    Prune {
        /// 预演，只列出会删哪些、为什么留下哪些，不动手
        #[arg(short = 'n', long = "dry-run")]
        dry_run: bool,
        /// 多久没人碰才能删（支持 now、7d、24h 等；不给则用 aigit-disk.pruneExpire，默认 7d）
        #[arg(long)]
        expire: Option<String>,
        /// 只检查指定工作目录（不给则看全部工作目录）
        dirs: Vec<PathBuf>,
    },
    /// 只读查看上一圈结果、剩余空间和警报（不扫目录）
    Status,
    /// 由 aigit 调用：标准输入一行一个事件
    #[command(name = "on-event")]
    OnEvent,
    #[command(name = "_tick", hide = true)]
    Tick,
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
    if let Cmd::Settings = cli.cmd {
        let all = [Setting::enabled(NAME, true, "空间紧时在后台清理旧缓存")];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let start = cli.global.start()?;
    let repo = Repo::discover(&start)?;

    match &cli.cmd {
        Cmd::Settings => unreachable!("上面已经答完"),
        Cmd::Install | Cmd::Uninstall => {
            let on = matches!(cli.cmd, Cmd::Install);
            let keys = format_point_keys(REGISTER_POINTS);
            let mut res = set_registered_points_with_events(
                &repo.common_dir,
                NAME,
                REGISTER_POINTS,
                SUBSCRIBED_EVENTS,
                on,
            )?;
            if aigit_plugin_kit::daemon::register(&repo, NAME, on)? {
                res["changed"] = serde_json::json!(true);
            }
            let text = if on {
                format!("aigit-disk：已登记到 {keys}，空间紧时在后台清理旧缓存")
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
        #[cfg(target_os = "macos")]
        Cmd::Compare { rebuild } => {
            let result = aigit_disk::compare_usage(&repo, *rebuild)?;
            let text = result.render();
            let ok = result.matches();
            cli.global.say(result.json(), text);
            if !ok {
                std::process::exit(1);
            }
        }
        Cmd::Clean { dry_run, now, dirs } => {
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
                &SweepOptions {
                    dry_run: *dry_run,
                    now_mode: *now,
                    manual: true,
                    filter_dirs: resolved_dirs,
                },
            )?;
            cli.global.say(outcome.to_json(), outcome.render_text());
        }
        Cmd::Prune {
            dry_run,
            expire,
            dirs,
        } => {
            let cfg = Config::load(&repo)?;
            let effective_expire = match expire.as_deref() {
                Some(raw) => parse_prune_expire("--expire", Some(raw), "usage")?,
                None => cfg.prune_expire.clone(),
            };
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
            let outcome = prune::run(
                &repo,
                &cfg,
                &PruneOptions {
                    dry_run: *dry_run,
                    expire: effective_expire,
                    filter_dirs: resolved_dirs,
                    start,
                },
            )?;
            cli.global.say(outcome.to_json(), outcome.render_text());
        }
        Cmd::Status => {
            let report = status::collect(&repo)?;
            let text = status::render(&report);
            cli.global.say(report, text);
        }
        Cmd::Tick => events::handle(&repo, &[])?,
        Cmd::OnEvent => {
            let mut input = Vec::new();
            let _ = std::io::stdin().read_to_end(&mut input);
            events::handle(&repo, &input)?;
        }
        Cmd::Sweep => {
            let outcome = sweep::run(&repo, &SweepOptions::default())?;
            if matches!(
                outcome,
                sweep::SweepOutcome::Busy | sweep::SweepOutcome::PartialBusy(_)
            ) {
                cli.global.say(outcome.to_json(), outcome.render_text());
            }
        }
    }
    Ok(())
}
