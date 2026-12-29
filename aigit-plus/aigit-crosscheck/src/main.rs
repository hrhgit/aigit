//! `aigit-crosscheck` 的命令行。

use aigit_crosscheck::git::Repo;
use aigit_crosscheck::{NAME, REGISTER_POINTS, Result, aigit, check, locks, report, state, tell};
use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::format_point_keys;
use aigit_plugin_kit::settings;
use clap::{Parser, Subcommand};
use std::io::Read;
use std::path::Path;

fn install_about() -> String {
    format!(
        "登记到 {}：有新版本、主干动了就检查一遍",
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!(
        "先撤清已发提醒，再从 {} 撤掉登记",
        format_point_keys(REGISTER_POINTS)
    )
}

#[derive(Parser)]
#[command(
    name = "aigit-crosscheck",
    version,
    about = "提前发现不碰同一个文件的冲突并提醒 agent"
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
    /// 看记下的命中，和落地之后测试真坏的情况对照
    Status,
    /// 现在就检查一遍
    Check,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 由 aigit 调用：收到事件后检查一遍
    #[command(name = "on-event")]
    OnEvent,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-crosscheck", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let g = &cli.global;
    if let Cmd::Settings = cli.cmd {
        let all = aigit_crosscheck::unique::settings();
        g.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let repo = Repo::discover(&g.start()?)?;
    match cli.cmd {
        Cmd::Settings => unreachable!("上面已经答完"),
        Cmd::Install => {
            // 仅持 manage.lock 串行化登记修改，不持 check.lock 执行外部命令，也不阻断并发事件检查。
            let _manage = locks::lock_manage(&repo)?;
            let keys = format_point_keys(REGISTER_POINTS);
            let text = format!(
                "aigit-crosscheck：已登记到 {keys}。有新版本、主干动了就检查一遍，命中记在 aigit crosscheck status 里并提醒 agent（aigit-crosscheck.tell 默认开）"
            );
            let out = aigit_plugin_kit::aigit::set_registered_points_with_events(
                &repo.common_dir,
                NAME,
                REGISTER_POINTS,
                check::TRIGGERS,
                true,
            )?;
            drop(_manage);
            g.say(out, text);
        }
        Cmd::Uninstall => {
            // 先撤清全部已发提醒，再撤掉登记：若清理中断仍保留登记与重试入口；
            // 期间由 uninstall.lock 阻止新事件与手动检查提交。
            let uninstall = locks::lock_uninstall(&repo)?;
            let held_locks = uninstall.held_paths();
            if let Some(plan) = commit_uninstall(&repo, &held_locks)? {
                tell::deliver(&repo, &plan, &held_locks)?;
            }
            let out = repo.set_registered_points(NAME, REGISTER_POINTS, false)?;
            drop(uninstall);
            let keys = format_point_keys(REGISTER_POINTS);
            g.say(out, format!("aigit-crosscheck：已从 {keys} 撤掉登记"));
        }
        Cmd::Status if g.json => g.say(report::answer(&repo)?, ""),
        Cmd::Status => g.say("", report::render_text(&report::collect(&repo)?)),
        Cmd::Check => {
            let r = check::run(&repo)?;
            let text = format!(
                "aigit-crosscheck：查了 {} 个改动，命中还在 {} 条，新的 {} 条",
                r.changes, r.active, r.new
            );
            g.say(serde_json::to_string(&r)?, text);
        }
        Cmd::OnEvent => {
            let mut input = String::new();
            std::io::stdin().read_to_string(&mut input)?;
            // 事件只当成“该去看看了”：有关心的种类就按现在的情况整个查一遍。
            let wanted = input.lines().any(|l| {
                serde_json::from_str::<serde_json::Value>(l).is_ok_and(|v| {
                    v["kind"]
                        .as_str()
                        .is_some_and(|k| check::TRIGGERS.contains(&k))
                })
            });
            if wanted {
                check::run_if_installed(&repo)?;
            }
        }
    }
    Ok(())
}

/// 持 `manage.lock` + `uninstall.lock` 时短持 `check.lock` 推进卸载代数并登记清理计划，
/// 放开 `check.lock` 后再按目录等在途投递结束并执行 `--clear`，最后在 `check.lock` 外撤登记。
fn commit_uninstall(repo: &Repo, held_locks: &[&Path]) -> Result<Option<tell::DeliveryPlan>> {
    let mut orphans: Option<Vec<(String, String)>> = None;
    loop {
        if orphans.is_none() && matches!(state::inspect(repo)?, state::Loaded::Corrupt(_)) {
            orphans = Some(aigit::agent_held_keys(repo, held_locks, tell::KEY_PREFIX));
        }
        let mut writer = state::lock(repo)?;
        let loaded = state::inspect(repo)?;
        if matches!(loaded, state::Loaded::Corrupt(_)) && orphans.is_none() {
            drop(writer);
            continue;
        }
        writer.advance_generation()?;
        let (mut st, corrupt_why) = match loaded {
            state::Loaded::Missing => return Ok(None),
            state::Loaded::Valid(st) => (st, None),
            state::Loaded::Corrupt(why) => (
                state::State {
                    recovered: true,
                    ..state::State::default()
                },
                Some(why),
            ),
        };
        let orphan_slice = corrupt_why
            .as_ref()
            .map(|_| orphans.as_deref().unwrap_or(&[]));
        let draft = tell::Draft::prepare(&st, &[], orphan_slice);
        if let Some(why) = corrupt_why.as_deref() {
            state::quarantine(repo, why);
        }
        let plan = tell::commit(
            &writer,
            &mut st,
            draft,
            orphan_slice,
            false,
            corrupt_why.is_some(),
        )?;
        return Ok(Some(plan));
    }
}
