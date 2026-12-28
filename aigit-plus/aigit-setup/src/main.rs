//! `aigit-setup`：命令行入口（作为 `aigit setup` 使用）。

use aigit_plugin_kit::{Global, out};
use aigit_setup::check::{self, CheckOpts};
use aigit_setup::config::Role;
use aigit_setup::on_event;
use aigit_setup::plan::{self, SetupOpts};
use aigit_setup::remove::{self, RemoveOpts};
use aigit_setup::{PROGRAM, render};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "aigit-setup",
    version,
    about = "一条命令把仓库的中心、插件和 agent 宿主 hook 配好",
    after_help = "管理托管插件清单：\n  去掉一个插件：aigit setup --skip <插件>（如 aigit setup --skip bigfile）\n  装回跳过的插件：aigit setup --no-skip（清除 --only 用 aigit setup --no-only）"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    /// 仓库角色（目前只有 local；多机同步请用 --remote <远端>）
    #[arg(long, value_enum)]
    role: Option<Role>,

    /// 接上多机同步（可传 git 远端名如 origin，或远端地址 URL/路径/host:path）
    #[arg(long, value_name = "远端", conflicts_with_all = ["check", "remove"])]
    remote: Option<String>,

    #[command(flatten)]
    multi: aigit_setup::multi::Options,

    /// 设置本机机器名（写入本仓库 aigit.machineName；不给时沿用已有配置或默认主机名）
    #[arg(long = "machine-name", value_name = "名", conflicts_with_all = ["check", "remove"])]
    machine_name: Option<String>,

    /// 只装这些插件（逗号分隔或重复传入；与 --skip 互斥；清除用 --no-only）
    #[arg(long, value_delimiter = ',', conflicts_with_all = ["skip", "no_only"])]
    only: Option<Vec<String>>,

    /// 跳过这些插件（逗号分隔或重复传入；与 --only 互斥；装回用 --no-skip）
    #[arg(long, value_delimiter = ',', conflicts_with_all = ["only", "no_skip"])]
    skip: Option<Vec<String>>,

    /// 清除记住的 --only 清单，恢复默认插件列表
    #[arg(long = "no-only", conflicts_with = "only")]
    no_only: bool,

    /// 清除记住的 --skip 清单，把之前跳过的插件装回来
    #[arg(long = "no-skip", conflicts_with = "skip")]
    no_skip: bool,

    /// 把 agent 宿主 hook 装到用户全局（或从用户全局卸掉）；默认就是用户全局
    #[arg(long = "global", conflicts_with = "project_scope")]
    global_scope: bool,

    /// 把 agent 宿主 hook 装到当前仓库（或从当前仓库卸掉）
    #[arg(long = "project", conflicts_with = "global_scope")]
    project_scope: bool,

    /// 只列出要做的每一步，不动手
    #[arg(long, conflicts_with = "check")]
    dry_run: bool,

    /// 修复中断或遗留状态（移开不兼容的插件状态、补认领纯插件宿主配置、清除失效的本地标准 `.program` 登记）
    #[arg(long, conflicts_with_all = ["check", "remove", "purge", "host"])]
    repair: bool,

    /// 只检查中心、插件登记、PATH、宿主 hook 与版本一致性
    #[arg(long, conflicts_with_all = ["dry_run", "remove", "purge"])]
    check: bool,

    /// 卸掉插件登记与宿主 hook（默认保留中心）
    #[arg(long)]
    remove: bool,

    /// 与 --remove 一起用：同时删除中心（.git/aigit/、refs/aigit/* 与 aigit 钩子）
    #[arg(long, requires = "remove")]
    purge: bool,

    /// 只接入、预演、检查或移除这一家宿主的原生 hook（随包宿主或本仓库已登记的宿主）
    #[arg(
        long,
        value_name = "id",
        conflicts_with_all = ["role", "remote", "machine_name", "only", "skip", "no_only", "no_skip", "purge", "main"]
    )]
    host: Option<String>,

    /// 建中心时指定主干起始分支（透传给 aigit init --main）
    #[arg(long, value_name = "分支")]
    main: Option<String>,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

fn status_about() -> String {
    format!(
        "查看 setup 在 {} 的登记与警报（供 `aigit status` 调用）",
        on_event::register_keys_text()
    )
}

#[derive(Subcommand)]
enum Cmd {
    #[command(about = status_about())]
    Status,
    /// 内部入口：由 `aigit` 在有事件时调用，处理 `dir_connected`
    #[command(name = "on-event", hide = true)]
    OnEvent,
    #[command(name = "_tick", hide = true)]
    Tick,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);

    match dispatch(&cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => cli.global.fail(PROGRAM, &e, 1),
    }
}

fn dispatch(cli: &Cli) -> aigit_setup::Result<i32> {
    let start = cli.global.start()?;
    let global_scope = cli.global_scope || !cli.project_scope;
    if let Some(cmd) = &cli.cmd {
        return match cmd {
            Cmd::Status => {
                let val = on_event::run_status(&start)?;
                cli.global
                    .say(val.to_string(), on_event::render_status_text(&val));
                Ok(0)
            }
            Cmd::OnEvent => {
                on_event::run_on_event(&start)?;
                Ok(0)
            }
            Cmd::Tick => {
                let git = aigit_plugin_kit::git::Git::discover(&start, false)?;
                on_event::tick(&git, &start)?;
                Ok(0)
            }
        };
    }
    let json = cli.global.json;
    let mut emit = |msg: &str| {
        if !json {
            out::line(msg);
        }
    };

    if cli.check {
        let report = check::run_check(&CheckOpts {
            start,
            role: cli.role,
            only: cli.only.clone(),
            skip: cli.skip.clone(),
            no_only: cli.no_only,
            no_skip: cli.no_skip,
            global: global_scope,
            host: cli.host.clone(),
        })?;
        cli.global.say(
            serde_json::to_string(&report)?,
            render::render_check(&report),
        );
        return Ok(if report.ok { 0 } else { 1 });
    }

    if cli.remove {
        let report = remove::run_remove(
            &RemoveOpts {
                start,
                role: cli.role,
                only: cli.only.clone(),
                skip: cli.skip.clone(),
                no_only: cli.no_only,
                no_skip: cli.no_skip,
                global: global_scope,
                dry_run: cli.dry_run,
                purge: cli.purge,
                host: cli.host.clone(),
            },
            &mut emit,
        )?;
        cli.global
            .say(serde_json::to_string(&report)?, render::render_run(&report));
        return Ok(if report.ok { 0 } else { 1 });
    }

    let report = plan::run_setup(
        &SetupOpts {
            start,
            role: cli.role,
            only: cli.only.clone(),
            skip: cli.skip.clone(),
            no_only: cli.no_only,
            no_skip: cli.no_skip,
            global: global_scope,
            dry_run: cli.dry_run,
            repair: cli.repair,
            main_branch: cli.main.clone(),
            remote: cli.remote.clone(),
            multi: cli.multi.clone(),
            machine_name: cli.machine_name.clone(),
            host: cli.host.clone(),
        },
        &mut emit,
    )?;
    cli.global
        .say(serde_json::to_string(&report)?, render::render_run(&report));
    Ok(if report.ok { 0 } else { 1 })
}
