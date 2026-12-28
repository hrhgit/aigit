//! `aigit-settings`：看和改设置（作为 `aigit settings` 使用）。

use aigit_plugin_kit::Global;
use aigit_plugin_kit::git::Git;
use aigit_setup::settings::{declared, edit, list};
use clap::{Parser, Subcommand};
use serde_json::Value;

const PROGRAM: &str = "aigit-settings";

#[derive(Parser)]
#[command(
    name = PROGRAM,
    version,
    about = "看和改设置。归仓库的改了对所有机器生效，归机器的只改这一台"
)]
struct Cli {
    #[command(flatten)]
    global: Global,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 改一项。能写多条的设置可以给几个值，原来的全部换掉
    Set {
        #[arg(value_name = "设置")]
        key: String,
        #[arg(value_name = "值", required = true, allow_hyphen_values = true)]
        values: Vec<String>,
    },
    /// 去掉一项，回到默认值
    Unset {
        #[arg(value_name = "设置")]
        key: String,
    },
    /// 打开一个开关。插件只有一个开关时写插件名就行，如 crosscheck
    On {
        #[arg(value_name = "开关")]
        name: String,
    },
    /// 关掉一个开关
    Off {
        #[arg(value_name = "开关")]
        name: String,
    },
}

fn main() {
    aigit_plugin_kit::version::handle(PROGRAM, env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = dispatch(&cli) {
        cli.global.fail(PROGRAM, &e, 1);
    }
}

fn dispatch(cli: &Cli) -> aigit_setup::Result<()> {
    let start = cli.global.start()?;
    let git = Git::discover(&start, false)?;
    let switch = |name: &str, on: &str| {
        let key = edit::switch_key(&declared(&git, &start)?, name)?;
        edit::apply(&git, &start, &key, &[on.into()])
    };
    let said = match &cli.cmd {
        None => {
            let report = list::collect(&git, &start)?;
            let json = serde_json::to_string(&report)?;
            cli.global.say(json, list::render(&report));
            return Ok(());
        }
        Some(Cmd::Set { key, values }) => edit::apply(&git, &start, key, values)?,
        Some(Cmd::Unset { key }) => edit::apply(&git, &start, key, &[])?,
        Some(Cmd::On { name }) => switch(name, "true")?,
        Some(Cmd::Off { name }) => switch(name, "false")?,
    };
    cli.global.say(&said, text(&said));
    Ok(())
}

fn text(said: &Value) -> String {
    let key = said["key"].as_str().unwrap_or_default();
    let values: Vec<_> = said["values"].as_array().into_iter().flatten().collect();
    let value = match values[..] {
        [] => "默认值".to_string(),
        _ => {
            let each = values.iter().filter_map(|v| v.as_str());
            each.collect::<Vec<_>>().join("、")
        }
    };
    let repo = said["scope"] == "repo";
    let mut text = match (said["changed"] == true, said["entry"]["entry"].as_i64()) {
        (true, _) if repo => format!("{key} 已改成 {value}，对所有机器生效"),
        (true, _) => format!("{key} 已改成 {value}，只影响这台机器"),
        (false, Some(entry)) => format!(
            "{key} 的改动还在排队（{entry} 号），落地后生效。看进展：aigit queue wait {entry}"
        ),
        (false, None) => format!("{key} 本来就是 {value}"),
    };
    let taken = said["taken"].as_object().into_iter().flatten();
    let taken: Vec<_> = taken.map(|(key, _)| key.as_str()).collect();
    if !taken.is_empty() {
        text += &format!(
            "\n第一次建仓库设置，这台机器上写着的也一起放了进去：{}",
            taken.join("、")
        );
    }
    text
}
