//! `aigit-crosscheck` 的命令行。

use aigit_crosscheck::git::Repo;
use aigit_crosscheck::{NAME, Result, check, report, state, tell};
use aigit_plugin_kit::Global;
use clap::{Parser, Subcommand};
use std::io::Read;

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
    /// 登记到 aigit.onEvent：有新版本、主干动了就检查一遍
    Install,
    /// 从 aigit.onEvent 撤掉登记
    Uninstall,
    /// 看记下的命中，和落地之后测试真坏的情况对照
    Status,
    /// 现在就检查一遍
    Check,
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
    let repo = Repo::discover(&g.start()?)?;
    match cli.cmd {
        Cmd::Install | Cmd::Uninstall => {
            let on = matches!(cli.cmd, Cmd::Install);
            if !on && state::exists(&repo) {
                let _lock = state::lock(&repo)?;
                let (mut st, quarantined) = state::load(&repo, true)?;
                st.held.clear();
                tell::clear_all_told(&repo, &mut st, quarantined);
                state::save(&repo, &st)?;
            }
            let text = if on {
                "aigit-crosscheck：已登记。有新版本、主干动了就检查一遍，命中记在 aigit crosscheck status 里并提醒 agent（aigit-crosscheck.tell 默认开）"
            } else {
                "aigit-crosscheck：已撤掉登记"
            };
            g.say(
                repo.set_points(NAME, &["--on-event", "--status"], on)?,
                text,
            );
        }
        Cmd::Status => {
            let s = report::collect(&repo)?;
            g.say(serde_json::to_string(&s)?, report::render_text(&s));
        }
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
                check::run(&repo)?;
            }
        }
    }
    Ok(())
}
