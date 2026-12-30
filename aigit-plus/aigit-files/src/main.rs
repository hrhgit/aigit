//! 分类当前工作目录的被忽略文件，并报告可能进版本的私密文件。

mod ignored;
mod paths;
mod status;

use aigit_plugin_kit::aigit::Point;
use aigit_plugin_kit::fileclass::{Declarations, Matcher};
use aigit_plugin_kit::git::{self, Git};
use aigit_plugin_kit::settings::{self, Setting};
use aigit_plugin_kit::{Global, Result, err};
use clap::{Parser, Subcommand};
use serde::Serialize;
use serde_json::json;
use std::path::Path;

const NAME: &str = "files";
const POINTS: &[Point] = &[Point::Status];

#[derive(Parser)]
#[command(name = "aigit files", about = "列出被忽略的文件类别并报告私密文件")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    cmd: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// 登记到 aigit.status
    Install,
    /// 撤掉 aigit.status 登记
    Uninstall,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 检查各工作目录是否有私密文件可能进版本
    Status,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(error) = run(&cli) {
        cli.global.fail("aigit-files", &error, 1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    if let Some(Action::Settings) = cli.cmd {
        let all = [Setting::enabled(NAME, true, "私密文件可能进版本时报警")];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let start = cli.global.start()?;
    let Some(action) = &cli.cmd else {
        return list(&start, &cli.global);
    };
    let git = Git::discover(&start, false)?;
    match action {
        Action::Install | Action::Uninstall => {
            let install = matches!(action, Action::Install);
            let result = git.set_registered_points(NAME, POINTS, install)?;
            let text = if install {
                "已登记私密文件报警"
            } else {
                "已撤掉私密文件报警登记"
            };
            cli.global.say(
                json!({"ok": true, "installed": result["installed"], "changed": result["changed"]}),
                text,
            );
        }
        Action::Settings => unreachable!("上面已经答完"),
        Action::Status => status::run(&git, &cli.global)?,
    }
    Ok(())
}

fn list(start: &Path, global: &Global) -> Result<()> {
    let dirs = git::discover_dirs(start, false)?;
    let Some(dir) = dirs.worktree else {
        return err("not_a_worktree", "请在 Git 工作目录中运行 aigit files");
    };
    let declarations = Declarations::read(&dir)?;
    let mut matcher = Matcher::default();
    let items = ignored::scan(&dir, &declarations, &mut matcher)?;
    let exposed = status::exposed(&dir, &declarations.private, &mut matcher)?;
    if global.json {
        #[derive(Serialize)]
        struct Report<'a> {
            #[serde(flatten)]
            dir: paths::Directory<'a>,
            ok: bool,
            items: &'a [ignored::Item],
            exposed: &'a [status::Exposed],
        }
        aigit_plugin_kit::out::line(serde_json::to_string(&Report {
            dir: paths::Directory::new(&dir),
            ok: true,
            items: &items,
            exposed: &exposed,
        })?);
    } else {
        aigit_plugin_kit::out::line(ignored::render(&items, &exposed));
    }
    Ok(())
}
