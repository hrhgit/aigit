mod apply;
mod experiments;
mod history;
mod merge;
mod repo;
mod status;
mod trials;
mod undo;

use aigit_plugin_kit::aigit::Point;
use aigit_plugin_kit::settings::{self, Setting};
use aigit_plugin_kit::{Error, Global};
use clap::{Parser, Subcommand};
use repo::Repo;
use serde_json::json;

type Result<T> = std::result::Result<T, Failure>;

struct Failure {
    error: Error,
    paths: Option<Vec<String>>,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self { error, paths: None }
    }
}

impl Failure {
    fn paths(code: &'static str, message: &str, paths: Vec<String>) -> Self {
        Self {
            error: Error::new(code, format!("{message}\n{}", paths.join("\n"))),
            paths: Some(paths),
        }
    }

    fn fail(self, global: &Global) -> ! {
        if global.json
            && let Some(paths) = self.paths
        {
            let mut value = self.error.to_json();
            value["data"] = json!({"paths": paths});
            aigit_plugin_kit::out::line(value);
            std::process::exit(1);
        }
        global.fail("aigit-line", &self.error, 1)
    }
}

const POINTS: &[Point] = &[Point::Status];

#[derive(Parser)]
#[command(name = "aigit line", about = "查看目录在主干上的改动")]
struct Cli {
    #[command(flatten)]
    global: Global,
    /// 目录或文件，默认当前目录
    path: Option<String>,
    /// 最多列多少次改动
    #[arg(long, default_value_t = 20)]
    limit: usize,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// 撤回一次改动，或只反做某个目录
    Undo {
        commit: String,
        #[arg(long)]
        only: Option<String>,
    },
    /// 将一个目录的内容退回到指定提交
    Back { commit: String, path: String },
    /// 暂存、切换和采用实验版本
    Try {
        #[command(subcommand)]
        action: Option<trials::Trial>,
    },
    /// 登记实验状态
    Install,
    /// 撤掉实验状态登记
    Uninstall,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 查看实验状态
    Status,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(error) = run(&cli) {
        error.fail(&cli.global);
    }
}

fn run(cli: &Cli) -> Result<()> {
    if let Some(Action::Settings) = cli.action {
        let all = [Setting::enabled("line", true, "显示各目录线的实验状态")];
        cli.global.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let start = cli.global.start()?;
    let repo = match cli.action {
        Some(Action::Install | Action::Uninstall | Action::Status) => Repo::open_center(&start)?,
        _ => Repo::open(&start)?,
    };
    match &cli.action {
        None => Ok(history::run(
            &repo,
            &cli.global,
            cli.path.as_deref(),
            cli.limit,
        )?),
        Some(Action::Undo { commit, only }) => match only {
            Some(path) => undo::scoped(&repo, &cli.global, commit, path, true),
            None => undo::revert(&repo, &cli.global, commit),
        },
        Some(Action::Back { commit, path }) => {
            undo::scoped(&repo, &cli.global, commit, path, false)
        }
        Some(Action::Try { action }) => trials::run(&repo, &cli.global, action.as_ref()),
        Some(Action::Install | Action::Uninstall) => {
            let install = matches!(cli.action, Some(Action::Install));
            if !install {
                status::uninstall(&repo)?;
            }
            let result = repo.git.set_registered_points("line", POINTS, install)?;
            cli.global.say(
                result,
                if install {
                    "已登记目录线状态"
                } else {
                    "已撤掉目录线状态登记"
                },
            );
            Ok(())
        }
        Some(Action::Settings) => unreachable!("上面已经答完"),
        Some(Action::Status) => status::run(&repo, &cli.global),
    }
}
