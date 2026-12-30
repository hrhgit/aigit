//! 后台底座：开机启动，隔一阵叫登记过的插件看看有没有要接着做的。
//! 它不认识具体插件，也不管它们的状态、锁和重试。
use aigit_plugin_kit::settings::{self, Setting};
use aigit_plugin_kit::{Error, Global, Result, git::Git};
use clap::{Parser, Subcommand};
use serde_json::json;

mod check;
mod daemon;
mod repos;
mod service;

#[derive(Parser)]
#[command(name = "aigit daemon", about = "后台底座：让中断的工作自动接着做")]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    action: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 把本仓库交给底座，底座没在跑就起来，并登记为登录时启动
    Install,
    /// 本仓库不再由底座管，没有别的仓库时底座也撤掉
    Uninstall,
    /// 底座在不在跑，各仓库上次核对得怎样
    Status,
    /// 列出可以设置的项（供 `aigit settings` 调用）
    Settings,
    /// 常驻运行，由系统服务调用
    Run {
        /// 只核对本仓库一次就退出
        #[arg(long)]
        once: bool,
    },
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    if let Err(e) = run(&cli) {
        cli.global.fail("aigit-daemon", &e, 1);
    }
}

fn run(cli: &Cli) -> Result<()> {
    let home = daemon::home()?;
    let here = || Git::discover(&cli.global.start()?, false);
    let (answer, text) = match cli.action {
        Action::Run { once: true } => {
            let text = if check::tick(&here()?)? {
                "已核对后台工作"
            } else {
                "后台工作正在核对"
            };
            (json!({"ok":true}), text.to_owned())
        }
        Action::Run { once: false } => {
            daemon::run(&home)?;
            (json!({"ok":true}), "底座已经在跑".into())
        }
        Action::Settings => {
            let title = "登录时启动后台底座，中断的工作自动接着做";
            let all = [Setting::enabled("daemon", true, title)];
            (settings::answer(&all), settings::text(&all))
        }
        Action::Install => {
            if let Some(why) = service::unsupported() {
                return Err(Error::new("unsupported", why));
            }
            let added = repos::set(&here()?.common_dir, true)?;
            let changed = service::install(&home)? || added;
            let text = "本仓库已交给底座，登录后自动启动，中断的工作一分钟内接着做";
            (json!({"ok":true,"changed":changed}), text.into())
        }
        Action::Uninstall => {
            let removed = repos::set(&here()?.common_dir, false)?;
            let alone = repos::list()?.is_empty();
            let changed = alone && service::uninstall(&home)? || removed;
            let text = if alone {
                "底座已撤掉"
            } else {
                "本仓库不再由底座管，别的仓库照旧"
            };
            (json!({"ok":true,"changed":changed}), text.into())
        }
        Action::Status => {
            let running = daemon::running(&home)?;
            let last = daemon::last(&home);
            let known = repos::list()?;
            let listed = here().is_ok_and(|git| known.contains(&git.common_dir));
            let installed = listed && service::installed(&home);
            let mut rows = vec![];
            let mut lines = vec![if running {
                format!("底座在跑，进程 {}", last["pid"])
            } else {
                "底座没在跑，用 aigit daemon install 启动".into()
            }];
            for dir in known {
                let dir = dir.to_string_lossy().into_owned();
                let said = &last["repos"][&dir];
                lines.push(match (said["at"].as_i64(), said["error"].as_str()) {
                    (None, _) => format!("{dir}：还没核对过"),
                    (_, Some(error)) => format!("{dir}：{error}"),
                    (Some(at), None) => {
                        let ago = aigit_plugin_kit::now() - at;
                        format!("{dir}：{ago} 秒前核对过，没有问题")
                    }
                });
                rows.push(json!({"dir":dir,"last":said}));
            }
            let pid = running.then(|| last["pid"].clone());
            let started = running.then(|| last["started"].clone());
            let mut answer = json!({
                "ok": true, "installed": installed, "registration": {"any": listed},
                "running": running, "pid": pid, "started": started, "repos": rows,
            });
            if !installed && let Some(why) = service::unsupported() {
                answer["unsupported"] = json!(why);
                lines.push(why.into());
            }
            (answer, lines.join("\n"))
        }
    };
    cli.global.say(answer, text);
    Ok(())
}

/// 系统服务相关的出错。
fn service_error(text: impl Into<String>) -> Error {
    Error::new("service", text)
}
