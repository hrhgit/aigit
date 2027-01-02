//! Read-only, on-demand code review. No event or installation hooks.
mod evidence;
mod facts;
mod languages;
mod search;
mod source;

use aigit_plugin_kit::{Global, Result, out};
use clap::Parser;

#[derive(Parser)]
#[command(
    name = "aigit-review",
    version,
    about = "从本次改动找全仓重复判断、语句和字段更新。支持 Go、Rust、Python、TypeScript 和 JavaScript"
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    /// 检查整个工作区，包括未修改的函数
    #[arg(long, conflicts_with = "base")]
    all: bool,
    /// 指定比较起点。默认用 HEAD 与 AIGit 主干的共同祖先，普通 Git 仓库用 HEAD
    #[arg(long, value_name = "提交")]
    base: Option<String>,
    /// 只检查一个语言组，可选 go、rust、python、typescript（含 javascript 和 JSX）
    #[arg(long, value_name = "语言")]
    language: Option<String>,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    if let Err(e) = run(&cli) {
        cli.global.fail("aigit-review", &e, 1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    let language = cli.language.as_deref().map(languages::family).transpose()?;
    let project = source::load(&cli.global.start()?, cli.all, cli.base.as_deref(), language)?;
    let report = evidence::report(project);
    if cli.global.json {
        out::line(serde_json::to_string(&report)?);
    } else {
        out::line(report.render());
    }
    Ok(())
}
