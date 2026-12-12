//! 限时执行子进程并在超时时强行终止整棵进程树（Unix 经进程组、Windows 经 Job Object）。

use super::ProcessGroupChild;
use std::io::{self, Read, Write};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const FIRST_POLL: Duration = Duration::from_millis(1);
const MAX_POLL: Duration = Duration::from_millis(50);
const PIPE_DRAIN_AFTER_KILL: Duration = Duration::from_millis(200);

/// 限时运行子进程的结果。
#[derive(Debug)]
pub enum TimedOutput {
    /// 子进程在时限内结束（退出码可能非 0）。
    Completed(Output),
    /// 超过时限，已终止并回收整棵进程树。
    TimedOut { elapsed: Duration },
}

/// 启动 `cmd`（独立成进程组 / Job Object）、写入可选 `input` 并收集 stdout/stderr；
/// `timeout` 为 `None` 表示不限时，`Some(limit)` 超出时限则强行终止整棵进程树并回收直接子进程。
pub fn run_with_timeout(
    cmd: &mut Command,
    input: Option<&[u8]>,
    timeout: Option<Duration>,
) -> io::Result<TimedOutput> {
    let stdin = if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = ProcessGroupChild::spawn(cmd)?;
    let started = Instant::now();

    let writer = input.map(|data| {
        let mut pipe = child.take_stdin().expect("piped stdin");
        let data = data.to_vec();
        thread::spawn(move || {
            let _ = pipe.write_all(&data);
        })
    });
    let (out_rx, out_thread) = spawn_pipe_reader(child.take_stdout().expect("piped stdout"));
    let (err_rx, err_thread) = spawn_pipe_reader(child.take_stderr().expect("piped stderr"));

    match timeout {
        None => {
            let status = child.wait()?;
            if let Some(w) = writer {
                let _ = w.join();
            }
            let stdout = out_rx.recv().unwrap_or_default();
            let stderr = err_rx.recv().unwrap_or_default();
            let _ = out_thread.join();
            let _ = err_thread.join();
            Ok(TimedOutput::Completed(Output {
                status,
                stdout,
                stderr,
            }))
        }
        Some(limit) => wait_with_deadline(
            &mut child, started, limit, writer, out_rx, out_thread, err_rx, err_thread,
        ),
    }
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut pipe: R,
) -> (mpsc::Receiver<Vec<u8>>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    (rx, handle)
}

#[allow(clippy::too_many_arguments)]
fn wait_with_deadline(
    child: &mut ProcessGroupChild,
    started: Instant,
    limit: Duration,
    writer: Option<JoinHandle<()>>,
    out_rx: mpsc::Receiver<Vec<u8>>,
    out_thread: JoinHandle<()>,
    err_rx: mpsc::Receiver<Vec<u8>>,
    err_thread: JoinHandle<()>,
) -> io::Result<TimedOutput> {
    let deadline = started + limit;
    let mut poll = FIRST_POLL;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return kill_and_timeout(
                        child, started, out_rx, out_thread, err_rx, err_thread,
                    );
                }
                let remaining = deadline.saturating_duration_since(now);
                thread::sleep(poll.min(remaining));
                poll = (poll * 2).min(MAX_POLL);
            }
            Err(e) => {
                let _ = child.kill_tree();
                return Err(e);
            }
        }
    };

    // 直接子进程已退出；在剩余时限内收回管道，防止子孙进程拉着管道不关导致卡住。
    let Some(stdout) = recv_before(&out_rx, deadline) else {
        return kill_and_timeout(child, started, out_rx, out_thread, err_rx, err_thread);
    };
    let Some(stderr) = recv_before(&err_rx, deadline) else {
        return kill_and_timeout(child, started, out_rx, out_thread, err_rx, err_thread);
    };
    let _ = out_thread.join();
    let _ = err_thread.join();
    if let Some(w) = writer {
        let _ = w.join();
    }
    Ok(TimedOutput::Completed(Output {
        status,
        stdout,
        stderr,
    }))
}

fn recv_before(rx: &mpsc::Receiver<Vec<u8>>, deadline: Instant) -> Option<Vec<u8>> {
    let left = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(left) {
        Ok(buf) => Some(buf),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => Some(Vec::new()),
    }
}

fn kill_and_timeout(
    child: &mut ProcessGroupChild,
    started: Instant,
    out_rx: mpsc::Receiver<Vec<u8>>,
    out_thread: JoinHandle<()>,
    err_rx: mpsc::Receiver<Vec<u8>>,
    err_thread: JoinHandle<()>,
) -> io::Result<TimedOutput> {
    let _ = child.kill_tree();
    let drain_until = Instant::now() + PIPE_DRAIN_AFTER_KILL;
    if recv_before(&out_rx, drain_until).is_some() {
        let _ = out_thread.join();
    }
    if recv_before(&err_rx, drain_until).is_some() {
        let _ = err_thread.join();
    }
    Ok(TimedOutput::TimedOut {
        elapsed: started.elapsed(),
    })
}
