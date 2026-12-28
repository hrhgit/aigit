//! `aigit-mergedriver`：合并驱动，解掉两边在同一处各插了几行的假冲突。

use aigit_mergedriver::git::Repo;
use aigit_mergedriver::{NAME, REGISTER_POINTS, Result, driver, install, status};
use aigit_plugin_kit::Global;
use aigit_plugin_kit::aigit::format_point_keys;
use aigit_plugin_kit::settings;
use clap::{Parser, Subcommand};

fn install_about() -> String {
    format!(
        "写好 git 的配置（{}）并登记到 {}，不往主干提交任何东西",
        install::REGISTER_KEYS.join("、"),
        format_point_keys(REGISTER_POINTS)
    )
}

fn uninstall_about() -> String {
    format!(
        "撤掉 git 的配置（{}）并从 {} 撤掉登记",
        install::REGISTER_KEYS.join("、"),
        format_point_keys(REGISTER_POINTS)
    )
}

#[derive(Parser)]
#[command(
    name = "aigit-mergedriver",
    version,
    about = "合并驱动：两边在同一处各插了几行时两边都留；配了懂语法的工具先交给它"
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
        /// 只配驱动，不写 merge.default（给在 .gitattributes 里按文件写 merge=aigit-mergedriver 的用法）
        #[arg(long)]
        no_default: bool,
    },
    #[command(about = uninstall_about())]
    Uninstall,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 装没装上、解掉了几份冲突、在哪些文件
    Status,
    /// 由 git 叫：%O %A %B %L %P [%S %X %Y]，结果写进 %A
    Driver {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let raw: Vec<String> = std::env::args().collect();
    // git 叫的入口不经过参数解析：文件名可能以 `-` 开头。只给一个
    // `--help`（或 `-h`）是人在问用法，git 至少给五个参数。
    let asks_help = matches!(&raw[2.min(raw.len())..], [one] if one == "--help" || one == "-h");
    if raw.get(1).map(String::as_str) == Some("driver") && !asks_help {
        std::process::exit(driver::main(&raw[2..]));
    }
    let cli = Cli::parse();
    if let Err(e) = dispatch(&cli) {
        cli.global.fail(NAME, &e, 1);
    }
}

fn dispatch(cli: &Cli) -> Result<()> {
    if let Cmd::Driver { args } = &cli.cmd {
        std::process::exit(driver::main(args));
    }
    let g = &cli.global;
    if let Cmd::Settings = cli.cmd {
        let all = install::settings();
        g.say(settings::answer(&all), settings::text(&all));
        return Ok(());
    }
    let repo = Repo::discover(&g.start()?, false)?;
    match &cli.cmd {
        Cmd::Install { no_default } => {
            let changed = install::install(&repo, *no_default)?;
            let st = install::state(&repo)?;
            let keys = format_point_keys(REGISTER_POINTS);
            let text = if st.as_default {
                format!(
                    "{NAME}：已装上并登记到 {keys}。属性里没写 merge 的文件合并有冲突时交给它，两边在同一处各插了几行的两边都留"
                )
            } else {
                format!(
                    "{NAME}：已装上驱动（未设 merge.default）并登记到 {keys}。在 .gitattributes 里写 merge={NAME} 的文件合并有冲突时交给它"
                )
            };
            let json = serde_json::json!({
                "ok": true,
                "installed": st.installed,
                "as_default": st.as_default,
                "changed": changed,
            });
            g.say(json, text);
        }
        Cmd::Uninstall => {
            let changed = install::uninstall(&repo)?;
            let st = install::state(&repo)?;
            let keys = format_point_keys(REGISTER_POINTS);
            let text = if !st.installed && st.driver.is_none() {
                format!("{NAME}：已拿掉并从 {keys} 撤掉登记，合并照 git 平常的做法")
            } else if changed {
                format!(
                    "{NAME}：已拿掉本仓库配置，但全局或外部配置里仍启用着这个驱动（用 git config --show-origin 查来源）"
                )
            } else {
                format!(
                    "{NAME}：本仓库没有配置可拿掉，但全局或外部配置里仍启用着这个驱动（用 git config --show-origin 查来源）"
                )
            };
            let json = serde_json::json!({
                "ok": true,
                "installed": st.installed,
                "as_default": st.as_default,
                "changed": changed,
            });
            g.say(json, text);
        }
        Cmd::Status => {
            let report = status::collect(&repo)?;
            g.say(&report, status::render(&report));
        }
        Cmd::Driver { .. } | Cmd::Settings => unreachable!(),
    }
    Ok(())
}
