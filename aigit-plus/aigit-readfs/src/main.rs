//! `aigit-readfs` 命令行：挂上一个目录，在挂载点里跑命令，卸载，输出碰过哪些文件。
//!
//! 退出码：命令跑了就照传命令的（被信号杀掉是 128 加信号号）；挂不上或正忙是 125；命令起不来
//! 是 126（找不到是 127）；别的（卸不掉、写不了 `--out`）是 124。命令自己也可能用这几个
//! 数，要分清就看 JSON 的 `ok`。

mod cli_connect;
mod cli_cow;
mod cli_follow;
mod cli_run;
mod cli_setup;
mod cli_setup_io;

use aigit_readfs::{Error, Mount, Record};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// 挂不上或正忙。
const EXIT_MOUNT: i32 = 125;
/// 命令起不来。
pub(crate) const EXIT_SPAWN: i32 = 126;
/// 命令找不到。
pub(crate) const EXIT_NOT_FOUND: i32 = 127;
/// 别的出错。
const EXIT_OTHER: i32 = 124;

#[derive(Parser)]
#[command(
    name = "aigit-readfs",
    version,
    about = "透明的读文件记录层：把目录原样挂出来，在里面跑命令，记下碰过哪些文件"
)]
struct Cli {
    #[command(flatten)]
    global: aigit_plugin_kit::Global,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 挂上目录，在挂载点里跑命令，卸载，输出 JSON（读了哪些、写了哪些、命令退出码）
    Run {
        /// 要挂的目录（默认当前目录）
        #[arg(id = "target_dir", long = "dir", value_name = "目录")]
        dir: Option<PathBuf>,
        /// JSON 写到这个文件，不写到标准输出（命令自己的输出也在标准输出上）
        #[arg(long, value_name = "文件")]
        out: Option<PathBuf>,
        /// 要跑的命令和参数
        #[arg(last = true, required = true, value_name = "命令")]
        command: Vec<String>,
    },
    /// 写时复制：把一个层目录叠在只读的下层上挂出来
    Cow {
        #[command(subcommand)]
        cmd: cli_cow::CowCmd,
    },
    /// 卸掉被杀掉的进程留下的挂载点（不给参数时清全部；给了 --mountpoint 或 --layer 时只清那一处）
    Clean {
        /// 只清这个挂载点上的残留
        #[arg(long, value_name = "目录", conflicts_with = "layer")]
        mountpoint: Option<PathBuf>,
        /// 只清这个层目录记着的挂载点上的残留
        #[arg(long, value_name = "目录", conflicts_with = "mountpoint")]
        layer: Option<PathBuf>,
    },
    /// 看这台机器能不能挂
    Check,
}

fn main() {
    aigit_plugin_kit::version::handle(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
    let cli = Cli::parse();
    if let Some(ref dir) = cli.global.dir
        && let Err(e) = std::env::set_current_dir(dir)
    {
        let code = fail(
            &Error::new("io", format!("切不到 {}：{e}", dir.display())),
            None,
        );
        std::process::exit(code);
    }
    let code = match cli.cmd {
        Cmd::Run { dir, out, command } => {
            let mount = |cwd: &Path| Mount::new(dir.as_deref().unwrap_or(cwd));
            cli_run::run(mount, out.as_deref(), &command)
        }
        Cmd::Cow { cmd } => cli_cow::main(cmd),
        Cmd::Clean { mountpoint, layer } => clean(mountpoint.as_deref(), layer.as_deref()),
        Cmd::Check => match aigit_readfs::check() {
            Ok(()) => {
                aigit_plugin_kit::out::line(json!({"ok": true}));
                0
            }
            Err(e) => fail(&e, None),
        },
    };
    std::process::exit(code);
}

fn clean(mountpoint: Option<&Path>, layer: Option<&Path>) -> i32 {
    let target = match (mountpoint, layer) {
        (Some(mp), _) => Ok(Some(mp.to_path_buf())),
        (None, Some(layer)) => aigit_readfs::cow_mountpoint(layer).map(Some),
        (None, None) => Ok(None),
    };
    let done = target.and_then(|mp| match mp {
        Some(mp) => Ok(if aigit_readfs::clean_mountpoint(&mp)? {
            if let Some(layer) = layer {
                aigit_readfs::clear_layer_session(layer);
            }
            vec![mp]
        } else {
            vec![]
        }),
        None => aigit_readfs::clean_stale(),
    });
    match done {
        Ok(cleaned) => {
            let cleaned: Vec<_> = cleaned.iter().map(|p| p.display().to_string()).collect();
            aigit_plugin_kit::out::line(json!({"ok": true, "cleaned": cleaned}));
            0
        }
        Err(e) => fail(&e, None),
    }
}

pub(crate) fn add_record(res: &mut Value, record: &Record) {
    if let (Value::Object(map), Value::Object(rec)) = (res, json!(record)) {
        map.extend(rec);
    }
}

/// JSON 写到 `--out`，没给就打到标准输出。
pub(crate) fn emit(value: &Value, out: Option<&Path>) -> Result<(), Error> {
    match out {
        Some(path) => std::fs::write(path, format!("{value}\n"))
            .map_err(|e| Error::new("io", format!("写不了 {}：{e}", path.display()))),
        None => {
            aigit_plugin_kit::out::line(value);
            Ok(())
        }
    }
}

/// 出错：那句话写到标准错误，JSON 照常输出，按“挂不上/忙”还是别的给退出码。
pub(crate) fn fail(e: &Error, out: Option<&Path>) -> i32 {
    fail_with_data(e, Value::Null, out)
}

/// 带附加结构化 `data` 字段的错误输出（如 `cow unmount` 遇忙列出 `holders`，S14）。
pub(crate) fn fail_with_data(e: &Error, data: Value, out: Option<&Path>) -> i32 {
    eprintln!("aigit-readfs：{}", e.message);
    let value = json!({
        "ok": false,
        "error": e.code,
        "message": e.message,
        "data": data,
    });
    if let Err(write_err) = emit(&value, out) {
        eprintln!("aigit-readfs：{}", write_err.message);
    }
    if aigit_readfs::is_mount_failure(e) {
        EXIT_MOUNT
    } else {
        EXIT_OTHER
    }
}
