//! `aigit-setup`：命令行入口（作为 `aigit setup` 使用）。

use aigit_plugin_kit::{Global, out};
use aigit_setup::check::{self, CheckOpts};
use aigit_setup::config::Role;
use aigit_setup::on_event;
use aigit_setup::plan::{self, SetupOpts};
use aigit_setup::remove::{self, RemoveOpts};
use aigit_setup::{PROGRAM, render};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "aigit-setup",
    version,
    about = "一条命令把仓库的中心、插件和 agent 宿主 hook 配好"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    /// 仓库角色：local（单机默认）、client（接上游服务器）、server（服务器）
    #[arg(long, value_enum)]
    role: Option<Role>,

    /// 只装这些插件（逗号分隔或重复传入；与 --skip 互斥）
    #[arg(long, value_delimiter = ',', conflicts_with = "skip")]
    only: Option<Vec<String>>,

    /// 跳过这些插件（逗号分隔或重复传入；与 --only 互斥）
    #[arg(long, value_delimiter = ',', conflicts_with = "only")]
    skip: Option<Vec<String>>,

    /// 把 agent 宿主 hook 装到用户全局（或从用户全局卸掉）；默认只改本仓库
    #[arg(long = "global")]
    global_scope: bool,

    /// 只列出要做的每一步，不动手
    #[arg(long, conflicts_with = "check")]
    dry_run: bool,

    /// 只检查中心、插件登记、PATH、宿主 hook 与版本一致性
    #[arg(long, conflicts_with_all = ["dry_run", "remove", "purge"])]
    check: bool,

    /// 卸掉插件登记与宿主 hook（默认保留中心）
    #[arg(long)]
    remove: bool,

    /// 与 --remove 一起用：同时删除中心（.git/aigit/、refs/aigit/* 与 aigit 钩子）
    #[arg(long, requires = "remove")]
    purge: bool,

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
}

fn wants_json_from_args() -> bool {
    std::env::args_os()
        .skip(1)
        .take_while(|a| a != "--")
        .any(|a| a == "--json")
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                e.exit();
            }
            if wants_json_from_args() {
                out::line(json!({
                    "ok": false,
                    "error": "usage",
                    "message": e.to_string().trim(),
                    "data": null,
                }));
                std::process::exit(2);
            }
            e.exit();
        }
    };

    match dispatch(&cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => cli.global.fail(PROGRAM, &e, 1),
    }
}

fn dispatch(cli: &Cli) -> aigit_setup::Result<i32> {
    let start = cli.global.start()?;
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
            global: cli.global_scope,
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
                global: cli.global_scope,
                dry_run: cli.dry_run,
                purge: cli.purge,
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
            global: cli.global_scope,
            dry_run: cli.dry_run,
            main_branch: cli.main.clone(),
        },
        &mut emit,
    )?;
    cli.global
        .say(serde_json::to_string(&report)?, render::render_run(&report));
    Ok(if report.ok { 0 } else { 1 })
}
