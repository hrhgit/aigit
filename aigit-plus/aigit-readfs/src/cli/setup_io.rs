//! 建写时复制工作树的底层 I/O、前置校验、可中断子进程（后台排空管道防死锁，C9）与守护进程握手（S19、M10、M15）。

use crate::fail;
use aigit_plugin_kit::fsutil::wait_backoff;
use aigit_plugin_kit::{aigit, git};
use aigit_readfs::timeouts::{BACKOFF_INITIAL, BACKOFF_MAX, DAEMON_EXIT_WAIT};
use aigit_readfs::{Error, Result, signal};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 统一建目录失败：区分普通错误与收到中断信号（M10）。
pub(crate) enum SetupFailure {
    Err(Error),
    Interrupted(i32),
}

impl From<Error> for SetupFailure {
    fn from(e: Error) -> Self {
        Self::Err(e)
    }
}

/// 统一输出建目录失败（普通错误或被信号中断后的 128+sig）。
pub(crate) fn emit_setup_failure(err: SetupFailure) -> i32 {
    match err {
        SetupFailure::Err(e) => fail(&e, None),
        SetupFailure::Interrupted(sig) => {
            let e = Error::new("interrupted", format!("收到信号 {sig}，已回滚清理"));
            eprintln!("aigit-readfs：{}", e.message);
            aigit_plugin_kit::out::line(e.to_json());
            128 + sig
        }
    }
}

pub(crate) fn check_interrupted() -> std::result::Result<(), SetupFailure> {
    if let Some(sig) = signal::try_take_stop() {
        return Err(SetupFailure::Interrupted(sig));
    }
    Ok(())
}

/// 可响应 `SIGINT`/`SIGTERM`/`SIGHUP` 中断的 git 子命令运行封装（M10 / C9）。
pub(crate) fn run_git_interruptible(
    cwd: &Path,
    args: &[&str],
) -> std::result::Result<String, SetupFailure> {
    check_interrupted()?;
    let mut child = git::command(cwd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::new("git", format!("无法启动 git：{e}")))?;
    let (status, stdout, stderr) = wait_child_interruptible(&mut child, "git", "等待 git 失败")?;
    let got = git::Out {
        code: status.code().unwrap_or(-1),
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    };
    Ok(got.checked(|| format!("git {}", args.join(" ")))?.text())
}

pub(crate) fn run_git_quiet(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = git::output(git::command(cwd).args(args), None)?;
    Ok(out.checked(|| format!("git {}", args.join(" ")))?.text())
}

pub(crate) fn run_aigit_connect_interruptible(
    workdir: &Path,
) -> std::result::Result<(Value, f64), SetupFailure> {
    check_interrupted()?;
    let start = Instant::now();
    let mut cmd = aigit::command(workdir);
    cmd.arg("connect")
        .arg(workdir)
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::new("aigit", format!("没能运行 aigit connect：{e}")))?;
    let (status, stdout, stderr) =
        wait_child_interruptible(&mut child, "aigit", "等待 aigit connect 失败")?;
    let connect_ms = start.elapsed().as_secs_f64() * 1000.0;
    let said: Value = serde_json::from_slice(&stdout).unwrap_or(Value::Null);
    if !status.success() || said["ok"] == Value::Bool(false) {
        let code = aigit_readfs::known_error_code(said["error"].as_str(), "aigit");
        let msg = said["message"]
            .as_str()
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let err = String::from_utf8_lossy(&stderr);
                let err = err.trim();
                if err.is_empty() {
                    "aigit connect 失败".to_string()
                } else {
                    err.to_string()
                }
            });
        return Err(Error::new(code, msg).into());
    }
    Ok((said, connect_ms))
}

fn spawn_drain<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = pipe {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    })
}

/// 等子进程结束同时由后台线程持续排空 `stdout`/`stderr` 管道，避免输出超过 64 KiB 管道缓冲时父子死锁（C9）。
pub(crate) fn wait_child_interruptible(
    child: &mut Child,
    code: &'static str,
    label: &str,
) -> std::result::Result<(ExitStatus, Vec<u8>, Vec<u8>), SetupFailure> {
    let out_reader = spawn_drain(child.stdout.take());
    let err_reader = spawn_drain(child.stderr.take());
    let mut step = BACKOFF_INITIAL;
    let status = loop {
        if let Some(sig) = signal::try_take_stop() {
            let _ = child.kill();
            let _ = child.wait();
            // 中断时不 join 管道读线程：子进程派生的孙进程（如脚本里的 sleep）可能仍握着写端，
            // 立即返回中断信号以马上开始回滚。
            drop(out_reader);
            drop(err_reader);
            return Err(SetupFailure::Interrupted(sig));
        }
        if let Some(st) = child
            .try_wait()
            .map_err(|e| Error::new(code, format!("{label}：{e}")))?
        {
            break st;
        }
        std::thread::sleep(step);
        step = (step * 2).min(BACKOFF_MAX);
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    Ok((status, stdout, stderr))
}

/// 校验自定义 `--layer`：不能已被活挂载锁着，也不能是非空已有层（S19）。
/// 返回 `true` 表示该层目录原本就存在（空目录）。
pub(crate) fn check_custom_layer_unused(layer: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(layer) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(Error::new("io", format!("{}：{e}", layer.display()))),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(Error::new(
                    "usage",
                    format!("层目录 {} 不能是符号链接", layer.display()),
                ));
            }
            if !meta.is_dir() {
                return Err(Error::new(
                    "usage",
                    format!("层目录 {} 已经存在且不是目录", layer.display()),
                ));
            }
        }
    }
    if aigit_readfs::is_layer_locked(layer)? {
        return Err(Error::new(
            "busy",
            format!(
                "层目录 {} 已经挂着了，不能用作新工作树的 --layer",
                layer.display()
            ),
        ));
    }
    if layer.join("tree").join(".git").exists() {
        return Err(Error::new(
            "usage",
            format!("层 {} 已经是工作树了", layer.display()),
        ));
    }
    if std::fs::read_dir(layer)
        .map_err(|e| Error::new("io", format!("{}：{e}", layer.display())))?
        .next()
        .is_some()
    {
        return Err(Error::new(
            "usage",
            format!(
                "层目录 {} 不是空的：请指定新路径或空目录作为 --layer",
                layer.display()
            ),
        ));
    }
    Ok(true)
}

fn handshake_timeout() -> Duration {
    aigit_readfs::testhook::mount_timeout()
}

fn read_log_tail(log_path: &Path) -> String {
    let text = std::fs::read_to_string(log_path).unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let start = lines.len().saturating_sub(8);
    lines[start..].join(" | ")
}

pub(crate) fn attach_log_on_err(f: SetupFailure, layer: &Path) -> SetupFailure {
    match f {
        SetupFailure::Err(mut err) => {
            let tail = read_log_tail(&layer.join("mount.log"));
            if !tail.is_empty() && !err.message.contains(&tail) {
                err.message = format!("{}（mount.log：{}）", err.message, tail);
            }
            SetupFailure::Err(err)
        }
        SetupFailure::Interrupted(sig) => SetupFailure::Interrupted(sig),
    }
}

pub(crate) fn spawn_mount_daemon(
    lower: &Path,
    layer: &Path,
    mountpoint: &Path,
    common_dir: &Path,
) -> std::result::Result<(u32, Value), SetupFailure> {
    check_interrupted()?;
    let exe = std::env::current_exe().map_err(|e| Error::new("io", e.to_string()))?;
    let log_path = layer.join("mount.log");
    let log = std::fs::File::create(&log_path)
        .map_err(|e| Error::new("io", format!("{}：{e}", log_path.display())))?;
    let mut cmd = Command::new(&exe);
    cmd.args(["cow", "mount", "--lower"])
        .arg(lower)
        .arg("--layer")
        .arg(layer)
        .arg("--mountpoint")
        .arg(mountpoint)
        .arg("--repo")
        .arg(common_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(log));
    aigit_plugin_kit::aigit::clear_detached_env(&mut cmd);
    signal::prepare_detached(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::new("mount", format!("启动后台挂载进程失败：{e}")))?;

    let read_res = wait_ready_line(&mut child, mountpoint)?;
    parse_daemon_ready(&mut child, mountpoint, &log_path, read_res)
}

fn wait_ready_line(
    child: &mut Child,
    mountpoint: &Path,
) -> std::result::Result<Option<std::io::Result<(usize, String)>>, SetupFailure> {
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let res = reader.read_line(&mut line).map(|n| (n, line));
        let _ = tx.send(res);
    });
    let deadline = Instant::now() + handshake_timeout();
    let mut step = BACKOFF_INITIAL;
    loop {
        if let Some(sig) = signal::try_take_stop() {
            terminate_failed_daemon(child, mountpoint);
            return Err(SetupFailure::Interrupted(sig));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(step.min(rem)) {
            Ok(res) => return Ok(Some(res)),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {
                step = (step * 2).min(BACKOFF_MAX);
            }
            Err(_) => return Ok(None),
        }
    }
}

fn parse_daemon_ready(
    child: &mut Child,
    mountpoint: &Path,
    log_path: &Path,
    read_res: Option<std::io::Result<(usize, String)>>,
) -> std::result::Result<(u32, Value), SetupFailure> {
    let Some(read_res) = read_res else {
        terminate_failed_daemon(child, mountpoint);
        let why = read_log_tail(log_path);
        return Err(Error::new(
            "mount",
            if why.is_empty() {
                "等待后台挂载进程就绪超时".to_string()
            } else {
                format!("等待后台挂载进程就绪超时（mount.log：{why}）")
            },
        )
        .into());
    };
    let (n, line) =
        read_res.map_err(|e| Error::new("mount", format!("读后台挂载进程输出失败：{e}")))?;
    if n > 0
        && let Ok(ready) = serde_json::from_str::<Value>(&line)
        && ready["ok"] == true
    {
        let pid = ready["pid"]
            .as_u64()
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or_else(|| child.id());
        return Ok((pid, ready));
    }
    terminate_failed_daemon(child, mountpoint);
    if let Ok(err_json) = serde_json::from_str::<Value>(&line)
        && let Some(msg) = err_json["message"].as_str()
    {
        let code = aigit_readfs::known_error_code(err_json["error"].as_str(), "mount");
        return Err(Error::new(code, msg).into());
    }
    let why = read_log_tail(log_path);
    Err(Error::new(
        "mount",
        if why.is_empty() {
            "后台挂载进程提前退出".to_string()
        } else {
            format!("后台挂载失败：{why}")
        },
    )
    .into())
}

fn terminate_failed_daemon(child: &mut Child, mountpoint: &Path) {
    signal::send(child.id(), 15, false);
    let exited = wait_backoff(DAEMON_EXIT_WAIT, BACKOFF_INITIAL, BACKOFF_MAX, || {
        Ok::<Option<()>, ()>(child.try_wait().ok().flatten().map(|_| ()))
    })
    .ok()
    .flatten()
    .is_some();
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = aigit_readfs::teardown::teardown(
        aigit_readfs::Target::UnregisteredMount { mountpoint },
        aigit_readfs::How::Lazy,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// C9 第 3 条回归：子进程向 stdout 与 stderr 均写出远超 64 KiB 管道缓冲的数据时，
    /// `wait_child_interruptible` 必须并发排空管道而不死锁，并完整收齐字节。
    #[test]
    fn wait_child_interruptible_drains_large_stdout_and_stderr_without_deadlock() {
        let mut child = Command::new("sh")
            .args([
                "-c",
                "head -c 262144 /dev/zero | tr '\\0' 'A'; head -c 262144 /dev/zero | tr '\\0' 'B' >&2",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (st, stdout, stderr) = wait_child_interruptible(&mut child, "io", "drain test")
            .ok()
            .unwrap();
        assert!(st.success());
        assert_eq!(stdout.len(), 262_144);
        assert_eq!(stderr.len(), 262_144);
    }
}
