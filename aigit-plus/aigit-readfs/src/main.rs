//! `aigit-readfs` 命令行：挂上一个目录，在挂载点里跑命令，卸载，输出碰过哪些文件。
//!
//! 退出码：命令跑了就照传命令的（被信号杀掉是 128 加信号号）；挂不上是 125；命令起不来
//! 是 126（找不到是 127）；别的（卸不掉、写不了 `--out`）是 124。命令自己也可能用这几个
//! 数，要分清就看 JSON 的 `ok`。

mod cli_cow;

use aigit_readfs::{Error, Mount, Record};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 挂不上。
const EXIT_MOUNT: i32 = 125;
/// 命令起不来。
const EXIT_SPAWN: i32 = 126;
/// 命令找不到。
const EXIT_NOT_FOUND: i32 = 127;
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
    /// 卸掉被杀掉的进程留下的挂载点
    Clean,
    /// 看这台机器能不能挂
    Check,
}

fn main() {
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
            run(mount, out.as_deref(), &command)
        }
        Cmd::Cow { cmd } => cli_cow::main(cmd),
        Cmd::Clean => match aigit_readfs::clean_stale() {
            Ok(cleaned) => {
                let cleaned: Vec<_> = cleaned.iter().map(|p| p.display().to_string()).collect();
                aigit_plugin_kit::out::line(json!({"ok": true, "cleaned": cleaned}));
                0
            }
            Err(e) => fail(&e, None),
        },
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

/// 挂上（`mount` 拿到当前目录），在挂载点里跑命令，卸载，输出 JSON。
/// 挂载前挡住 `SIGINT`/`SIGTERM`/`SIGHUP`，收到时先转发给子进程再干净卸载 FUSE，不留残留挂载点。
fn run(
    mount: impl FnOnce(&Path) -> Result<Mount, Error>,
    out: Option<&Path>,
    command: &[String],
) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => return fail(&Error::new("io", format!("当前目录：{e}")), out),
    };
    let signals_blocked = aigit_readfs::block_stop_signals().is_ok();
    let mount = match mount(&cwd) {
        Ok(mount) => mount,
        Err(e) => return fail(&e, out),
    };
    // 当前目录在原目录里时，命令在挂载点里对应的位置跑；不然在挂载点的根上跑。
    let here = std::fs::canonicalize(&cwd)
        .ok()
        .and_then(|c| mount.translate(&c))
        .unwrap_or_else(|| mount.mountpoint().to_path_buf());
    let mut cmd = Command::new(&command[0]);
    cmd.args(&command[1..])
        .current_dir(&here)
        .env("PWD", &here)
        .env("AIGIT_READFS_SOURCE", mount.source())
        .env("AIGIT_READFS_MOUNT", mount.mountpoint());
    if let Some(lower) = mount.lower() {
        cmd.env("AIGIT_READFS_LOWER", lower);
    }
    if signals_blocked {
        aigit_readfs::unblock_stop_signals_in_child(&mut cmd);
    }
    let source = mount.source().display().to_string();
    let lower = mount.lower().map(|p| p.display().to_string());
    let mountpoint = mount.mountpoint().display().to_string();

    let live_pid: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
    let received_sig = Arc::new(AtomicI32::new(0));
    if signals_blocked {
        let live = Arc::clone(&live_pid);
        let got = Arc::clone(&received_sig);
        let _ = std::thread::Builder::new()
            .name("readfs-sig".into())
            .spawn(move || {
                if let Ok(sig) = aigit_readfs::wait_stop_signal() {
                    got.store(sig, Ordering::SeqCst);
                    let pid = *live.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(pid) = pid {
                        aigit_readfs::send_signal(pid, sig);
                        // 若子进程吞掉 SIGTERM/SIGINT，宽限 2 秒后补 SIGKILL，避免卸载永远卡住。
                        for _ in 0..40 {
                            std::thread::sleep(Duration::from_millis(50));
                            if live.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                                return;
                            }
                        }
                        if let Some(still) = *live.lock().unwrap_or_else(|e| e.into_inner()) {
                            aigit_readfs::send_signal(still, aigit_readfs::SIGKILL);
                        }
                    }
                }
            });
    }

    let status = match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id();
            *live_pid.lock().unwrap_or_else(|e| e.into_inner()) = Some(pid);
            let early_sig = received_sig.load(Ordering::SeqCst);
            if early_sig > 0 {
                aigit_readfs::send_signal(pid, early_sig);
            }
            let st = child.wait();
            *live_pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
            st
        }
        Err(e) => Err(e),
    };
    let unmounted = mount.unmount();
    let status = match status {
        Ok(status) => status,
        Err(e) => {
            let not_found = e.kind() == std::io::ErrorKind::NotFound;
            let err = Error::new("command", format!("运行不了 {}：{e}", command[0]));
            fail(&err, out);
            return if not_found {
                EXIT_NOT_FOUND
            } else {
                EXIT_SPAWN
            };
        }
    };
    let unmounted = match unmounted {
        Ok(u) => u,
        Err(e) => return fail(&e, out),
    };
    let (mut code, mut signal) = aigit_readfs::exit_code(&status);
    let stop_sig = received_sig.load(Ordering::SeqCst);
    if stop_sig > 0 && signal.is_none() {
        signal = Some(stop_sig);
        code = 128 + stop_sig;
    }
    let mut res = json!({
        "ok": true,
        "exit_code": code,
        "signal": signal,
        "source": source,
        "mountpoint": mountpoint,
        "lazy_unmount": unmounted.lazy,
    });
    if let Some(lower) = lower {
        res["lower"] = json!(lower);
    }
    add_record(&mut res, &unmounted.record);
    if unmounted.lazy {
        eprintln!("aigit-readfs：命令留下的进程还在用挂载点，只能懒卸载；记录截到卸载那一刻");
    }
    match emit(&res, out) {
        Ok(()) => code,
        Err(e) => fail(&e, None),
    }
}

fn add_record(res: &mut Value, record: &Record) {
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

/// 出错：那句话写到标准错误，JSON 照常输出，按“挂不上”还是别的给退出码。
pub(crate) fn fail(e: &Error, out: Option<&Path>) -> i32 {
    eprintln!("aigit-readfs：{}", e.message);
    let value = e.to_json();
    if let Err(write_err) = emit(&value, out) {
        eprintln!("aigit-readfs：{}", write_err.message);
    }
    if e.is_mount_failure() {
        EXIT_MOUNT
    } else {
        EXIT_OTHER
    }
}
