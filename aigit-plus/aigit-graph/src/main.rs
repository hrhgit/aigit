//! `aigit-graph` 命令行：经 `aigit graph` 外部命令机制调用，返回 JSON。

use aigit_graph::{Graph, PARSER_VERSION, Repo, Result, cache};
use aigit_plugin_kit::Global;
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "aigit-graph",
    version,
    about = "代码里谁引用谁：查提交里哪些文件定义和引用了给定名字或路径，返回 JSON"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    cmd: Option<Cmd>,

    /// 要查的提交（默认主干 refs/aigit/main，没有主干时用 HEAD）
    #[arg(long, value_name = "提交")]
    commit: Option<String>,

    /// 要查的符号名字，可重复传入
    #[arg(short = 'n', long = "name", value_name = "名字")]
    names: Vec<String>,

    /// 要查的文件路径，可重复传入
    #[arg(short = 'p', long = "path", value_name = "路径")]
    paths: Vec<String>,

    /// 输出整棵树里所有路径的详情
    #[arg(long)]
    all: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// 显式清理旧版本、过期或超量的依赖图缓存
    Gc,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let mut cli = Cli::parse();
    // `aigit graph` 是给程序查的接口，无论有没有传 `--json` 都输出固定 JSON。
    cli.global.json = true;
    if let Err(e) = dispatch(&cli) {
        cli.global.fail("aigit-graph", &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    let repo = Repo::discover(&cli.global.start()?)?;
    if matches!(cli.cmd, Some(Cmd::Gc)) {
        let policy = repo.cache_policy()?;
        let stats = cache::gc_with_policy(repo.cache_dir(), PARSER_VERSION, policy);
        let out = json!({
            "ok": true,
            "parser_version": PARSER_VERSION,
            "removed_stale_version": stats.removed_stale_version,
            "removed_expired": stats.removed_expired,
            "removed_overflow": stats.removed_overflow,
            "removed_corrupt": stats.removed_corrupt,
            "removed_tmp": stats.removed_tmp,
            "kept": stats.kept,
        });
        aigit_plugin_kit::out::line(out);
        return Ok(());
    }
    let graph = Graph::build_opt(&repo, cli.commit.as_deref())?;
    let res = if cli.all {
        graph.query_all(&cli.names)
    } else {
        graph.query(&cli.names, &cli.paths)
    };
    aigit_plugin_kit::out::line(serde_json::to_string(&res)?);
    Ok(())
}
