//! User-local distribution packages. Repository registration stays with each plugin.

mod archive;
mod manifest;
mod store;

use aigit_plugin_kit::{Error, Global, Result, err, out, platform};
use clap::{Args, Parser, Subcommand};
use semver::Version;
use serde_json::json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

const PROGRAM: &str = "aigit-plugins";

#[derive(Parser)]
#[command(name = PROGRAM, version, about = "管理独立安装的 aigit 插件包")]
struct Cli {
    #[command(flatten)]
    global: Global,
    /// aigit 安装根目录，默认使用 AIGIT_INSTALL_ROOT 或 ~/.local/aigit
    #[arg(long, global = true)]
    install_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// 列出已启用的独立插件
    List,
    /// 从本地发行包安装或切换到指定版本
    Install(Source),
    /// 升级到本地发行目录中的新版
    Update(Source),
    /// 退回到上一次启用的版本
    Rollback { id: String },
    /// 卸载独立插件包，保留仓库配置和插件数据
    Remove { id: String },
    /// 运行独立包中当前生效的程序
    Exec {
        id: String,
        /// 包内的程序名，省略时使用 aigit-<插件名>
        #[arg(long)]
        bin: Option<String>,
        #[arg(last = true)]
        args: Vec<OsString>,
    },
}

#[derive(Args)]
struct Source {
    id: String,
    /// 指定本地压缩包，校验文件为相邻的 .sha256
    #[arg(long)]
    from: Option<PathBuf>,
    /// 精确选择一个版本
    #[arg(long)]
    version: Option<Version>,
}

fn main() {
    if let Some(name) = launcher_name() {
        match run_launcher(&name) {
            Ok(code) => std::process::exit(code),
            Err(error) => launcher_fail(&error),
        }
    }
    aigit_plugin_kit::version::handle(PROGRAM, env!("CARGO_PKG_VERSION"));
    let cli: Cli = aigit_plugin_kit::cli::parse(&[]);
    match run(&cli) {
        Ok(code) => std::process::exit(code),
        Err(e) => cli.global.fail(PROGRAM, &e, 1),
    }
}

fn run(cli: &Cli) -> Result<i32> {
    let start = cli.global.start()?;
    let install_dir = cli
        .install_dir
        .clone()
        .or_else(|| env_path("AIGIT_INSTALL_ROOT"))
        .or_else(|| platform::home_dir().map(|home| home.join(".local/aigit")));
    let Some(install_dir) = install_dir else {
        return err("install_dir", "找不到用户目录，请指定 --install-dir");
    };
    let source = platform::invoked_exe()
        .or_else(|_| std::env::current_exe())
        .ok();
    let store =
        store::Store::new(start.join(install_dir).join("plugins")).with_launcher_source(source);
    let (mut change, refresh_id) = match &cli.command {
        Action::List => {
            let plugins = store.list()?;
            let text = plugins
                .iter()
                .map(|plugin| format!("{} {}", plugin.id, plugin.version))
                .collect::<Vec<_>>()
                .join("\n");
            let text = if text.is_empty() {
                "没有独立安装的插件".into()
            } else {
                text
            };
            cli.global
                .say(json!({"ok": true, "plugins": plugins}), text);
            return Ok(0);
        }
        Action::Install(source) => (
            install(&store, &start, source, false)?,
            Some(source.id.as_str()),
        ),
        Action::Update(source) => (
            install(&store, &start, source, true)?,
            Some(source.id.as_str()),
        ),
        Action::Rollback { id } => (store.rollback(id)?, Some(id.as_str())),
        Action::Remove { id } => (store.remove(id)?, None),
        Action::Exec { id, bin, args } => {
            let exe = store.executable(id, bin.as_deref())?;
            let status = Command::new(exe)
                .current_dir(start)
                .env("AIGIT_EXE", aigit_plugin_kit::aigit::exe())
                .args(args)
                .status()?;
            return Ok(status.code().unwrap_or(1));
        }
    };
    if let Some(id) = refresh_id {
        if let Some(refresh) = refresh_registered_repo(&start, &store, id)? {
            change.changed |= refresh.changed;
            change.registration = Some(refresh);
        }
    }
    let mut response = json!({
        "ok": true,
        "changed": change.changed,
        "plugin": change.plugin,
    });
    if let Some(registration) = &change.registration {
        response["registration"] = serde_json::to_value(registration)?;
    }
    cli.global.say(response, change.text());
    Ok(0)
}

fn refresh_registered_repo(
    start: &Path,
    store: &store::Store,
    id: &str,
) -> Result<Option<store::RegistrationRefresh>> {
    let git = match aigit_plugin_kit::git::Git::discover(start, false) {
        Ok(git) => git,
        Err(error) if error.code == "not_a_repo" => return Ok(None),
        Err(error) => return Err(error),
    };
    let program_key = format!("aigit.{id}.program");
    if git
        .config(&program_key)?
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Ok(None);
    }
    let registered_key = format!("aigit.{id}.registered");
    let Some(recorded) = git.config_local(&registered_key)? else {
        return Ok(None);
    };
    let stable = store.stable_executable(id)?;
    if !managed_registration_path(store.plugin_dir(id), &recorded) {
        return Ok(None);
    }
    let stable_text = stable
        .to_str()
        .ok_or_else(|| Error::new("config", "稳定入口路径不是 UTF-8"))?;
    let changed = !same_path(&recorded, &stable);
    if changed {
        git.set_local_config(&registered_key, stable_text)?;
    }
    Ok(Some(store::RegistrationRefresh {
        changed,
        path: stable,
    }))
}

fn managed_registration_path(plugin_dir: PathBuf, recorded: &str) -> bool {
    let recorded = Path::new(recorded);
    let Ok(recorded) = recorded.canonicalize() else {
        return false;
    };
    let Ok(plugin_dir) = plugin_dir.canonicalize() else {
        return false;
    };
    recorded.starts_with(plugin_dir)
}

fn same_path(recorded: &str, target: &Path) -> bool {
    Path::new(recorded)
        .canonicalize()
        .ok()
        .is_some_and(|path| path == target)
}

fn install(
    store: &store::Store,
    start: &std::path::Path,
    source: &Source,
    update: bool,
) -> Result<store::Change> {
    let release = env_path("AIGIT_RELEASE_DIR")
        .or_else(|| platform::home_dir().map(|home| home.join("aigit-releases")));
    let release = release.map(|path| start.join(path).join("plugins"));
    let from = source.from.as_ref().map(|path| start.join(path));
    store.install(
        &source.id,
        from.as_deref(),
        source.version.as_ref(),
        release.as_deref(),
        update,
    )
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn launcher_name() -> Option<String> {
    let arg0 = std::env::args_os().next()?;
    let name = PathBuf::from(arg0).file_name()?.to_str()?.to_string();
    let stem = name
        .strip_suffix(std::env::consts::EXE_SUFFIX)
        .unwrap_or(&name);
    let id = stem.strip_prefix("aigit-")?;
    (id != "plugins" && manifest::valid_id(id)).then(|| stem.to_string())
}

fn run_launcher(name: &str) -> Result<i32> {
    let invoked = platform::invoked_exe()?;
    let bin = invoked
        .parent()
        .ok_or_else(|| Error::new("launcher", "无法确定独立插件入口目录"))?;
    let current = bin
        .parent()
        .filter(|path| path.ends_with("current") && bin.ends_with("bin"))
        .ok_or_else(|| Error::new("launcher", "无法确定独立插件当前目录"))?;
    let plugin = current
        .parent()
        .ok_or_else(|| Error::new("launcher", "无法确定独立插件目录"))?;
    let plugins = plugin
        .parent()
        .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some("plugins"))
        .ok_or_else(|| Error::new("launcher", "独立插件入口目录无效"))?;
    let id = plugin
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::new("launcher", "独立插件目录名无效"))?;
    let store = store::Store::new(plugins.to_path_buf());
    let executable = store.executable(id, Some(name))?;
    let mut command = Command::new(executable);
    command
        .current_dir(std::env::current_dir()?)
        .env("AIGIT_EXE", aigit_plugin_kit::aigit::exe())
        .env(platform::PLUGIN_LAUNCHER_ENV, &invoked)
        .args(std::env::args_os().skip(1));
    let status = command.status()?;
    Ok(status.code().unwrap_or(1))
}

fn launcher_fail(error: &Error) -> ! {
    let wants_json = std::env::args_os().any(|arg| arg == "--json");
    if wants_json {
        out::line(error.to_json());
    } else {
        eprintln!("aigit-plugins：{}", error.message);
    }
    std::process::exit(1)
}
