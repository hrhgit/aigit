//! `aigit-multi`：多机同步插件命令行入口（命令分发）。

use aigit_multi::{
    REGISTER_POINTS, Repo, Result, control,
    daemon::{self, BackgroundMode},
    err, events, forget,
    install::{self, InstallOpts},
    status, uninstall,
};
use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::format_point_keys;
use aigit_plugin_kit::settings;
use clap::{Parser, Subcommand};
use std::io::Read;

fn install_about() -> String {
    format!(
        "接上远端：登记到 {}、aigit.daemon.multi，写入 aigit-multi.remote 并开始多机同步",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!(
        "退出多机同步：从 {}、aigit.daemon.multi 撤掉登记，清除 aigit-multi.remote 等配置并注销远端现状单",
        format_point_keys(REGISTER_POINTS)
    )
}

#[derive(Parser)]
#[command(
    name = "aigit-multi",
    version,
    about = "多机同步插件：通过普通 git 远端共享主干与正在做的版本"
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
    Install {
        /// git 远端名（如 origin；须先用 git remote add 配好）
        remote: String,
        /// 只说要做什么，不推不拉不写配置
        #[arg(short = 'n', long = "dry-run")]
        dry_run: bool,
        /// 本机仓库搬了位置后覆盖远端同机器号现状单
        #[arg(long)]
        moved: bool,
        /// 只共用主干，写 aigit-multi.versions=false，不上传未落地版本与现状单
        #[arg(long = "main-only")]
        main_only: bool,
        /// 共享现状单与插件结论，关闭草稿传输
        #[arg(long, conflicts_with = "main_only")]
        no_drafts: bool,
        /// 启用现状单和草稿传输
        #[arg(long, conflicts_with_all=["main_only","no_drafts"])]
        drafts: bool,
        /// 额外的只拉远端，可重复
        #[arg(long, conflicts_with = "main_only")]
        also: Vec<String>,
        /// 向主远端和各只拉来源订阅变化和 Git 对象
        #[arg(long)]
        notify: bool,
    },
    #[command(about = uninstall_about())]
    Uninstall,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 暂停多机同步并等常驻同步程序退出（保留配置与远端身份，运行 start 恢复）
    Stop,
    /// 恢复多机同步并启动后台常驻同步程序
    Start,
    /// 运行同步程序（默认前台常驻；加 --once 走一轮即退）
    Run {
        /// 只走一轮就退出
        #[arg(long)]
        once: bool,
        #[arg(long, value_enum, hide = true, conflicts_with = "once")]
        background: Option<BackgroundMode>,
    },
    /// 手动观察仓库的引用变化，输出 v1 JSON 行
    Wait {
        /// 服务器上的裸仓库或工作目录
        repository: std::path::PathBuf,
        /// 第一次变化后返回
        #[arg(long)]
        once: bool,
        #[arg(long, hide = true)]
        connected: bool,
    },
    /// 只读查看同步状态、机器列表、等主干改动与警报（不碰远端）
    Status {
        /// `--json` 时也核对各工作目录有没有未记的改动（文字输出总会核对）
        #[arg(long)]
        local_record: bool,
    },
    /// 只列有哪些机器，比 status 快
    Machines,
    /// 注销一台不再来的机器（可给机器号前缀或机器名）
    Forget {
        /// 目标机器号前缀或机器名
        machine: String,
    },
    /// 由 aigit 调用：标准输入一行一个事件，仅在需要时拉起同步程序
    #[command(name = "on-event")]
    OnEvent,
    #[command(name = "_tick", hide = true)]
    Tick,
}

fn main() {
    aigit_plugin_kit::git::enable_git_lib();
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&["on-event"]);
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-multi", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    if let Cmd::Settings = cli.cmd {
        let all = aigit_multi::config::settings();
        let (json, text) = (settings::answer(&all), settings::text(&all));
        cli.global.say(json, text);
        return Ok(());
    }
    let start = cli.global.start()?;
    if let Cmd::Wait {
        repository,
        once,
        connected,
    } = &cli.cmd
    {
        return aigit_multi::notify::serve(&start.join(repository), *once, *connected);
    }
    let repo = Repo::discover(&start)?;

    match &cli.cmd {
        Cmd::Install {
            remote,
            dry_run,
            moved,
            main_only,
            notify,
            also,
            no_drafts,
            drafts,
        } => {
            let (val, text) = install::install(
                &repo,
                &InstallOpts {
                    remote: remote.clone(),
                    dry_run: *dry_run,
                    moved: *moved,
                    main_only: *main_only,
                    no_drafts: *no_drafts,
                    drafts: *drafts,
                    also: also.clone(),
                    notify: *notify,
                },
            )?;
            cli.global.say(val, text);
        }
        Cmd::Uninstall => {
            let (val, text) = uninstall::uninstall(&repo)?;
            cli.global.say(val, text);
        }
        Cmd::Stop => {
            let (val, text) = control::stop(&repo)?;
            cli.global.say(val, text);
        }
        Cmd::Start => {
            let (val, text) = control::start(&repo)?;
            cli.global.say(val, text);
        }
        Cmd::Run { once, background } => {
            if *once {
                let outcome = daemon::run_once(&repo)?;
                cli.global.say(outcome.to_json(), outcome.render_text());
            } else {
                if cli.global.json {
                    return err(
                        "usage",
                        "常驻模式的 aigit multi run 不支持 --json；单轮输出请加 --once",
                    );
                }
                daemon::run_daemon(&repo, *background)?;
            }
        }
        Cmd::Wait { .. } | Cmd::Settings => unreachable!(),
        Cmd::Machines => {
            let report = status::machines(&repo)?;
            let text = status::render_machines(&report);
            cli.global.say(report, text);
        }
        Cmd::Status { local_record } => {
            let with_record = *local_record || !cli.global.json;
            let report = status::collect(&repo, &start, with_record)?;
            let text = status::render(&report);
            cli.global.say(report, text);
        }
        Cmd::Forget { machine } => {
            let (val, text) = forget::run(&repo, machine)?;
            cli.global.say(val, text);
        }
        Cmd::Tick => {
            if !repo.is_daemon_running()?
                && aigit_multi::config::Config::load(&repo)?.idle_exit == 0
            {
                events::handle(&repo)?;
            }
        }
        Cmd::OnEvent => {
            let mut sink = Vec::new();
            // 排空标准输入防止调用方写管道 EPIPE；on-event 不解析输入内容，事件由常驻程序查中心读取。
            let _ = std::io::stdin().read_to_end(&mut sink);
            events::handle(&repo)?;
        }
    }
    Ok(())
}
