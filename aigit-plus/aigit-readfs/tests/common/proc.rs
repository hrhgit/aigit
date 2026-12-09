//! 带截止时间的子进程、首行读取与死挂载等待辅助（规则 2、规则 4）。

use super::{Scratch, git, mounted};
use aigit_plugin_kit::testing::{WAIT_LIMIT, run_output_timeout, wait_for_ok};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 使用统一截止时间 [`WAIT_LIMIT`] 运行子进程并收集输出；超时杀掉并报出卡在哪。
pub fn run_timeout(what: &str, cmd: &mut Command) -> Output {
    run_output_timeout(what, cmd, WAIT_LIMIT)
}

/// 等工作树 `HEAD` 追平到 `want`（规则 2：统一 120s 截止时间，超时报出当前 `HEAD` 与目标提交）。
pub fn wait_head(lab: &Scratch, dir: &Path, want: &str, what: &str) {
    wait_for_ok(what, || {
        let got = git(lab, dir, &["rev-parse", "HEAD"]);
        if got == want {
            Ok(())
        } else {
            Err(format!("dir={} HEAD={got} want={want}", dir.display()))
        }
    });
}

/// 等断连挂载点出现 `ENOTCONN` / 读目录失败（规则 2：统一 120s 截止时间并报最后状态）。
pub fn wait_dead_mount(what: &str, mp: &Path) {
    wait_for_ok(what, || match std::fs::read_dir(mp) {
        Err(_) => Ok(()),
        Ok(_) => Err(format!(
            "mp={} 仍可读，mounted={}",
            mp.display(),
            mounted(mp)
        )),
    });
}

/// 从守护进程 `stdout` 读一行，超过 `limit` 则杀掉子进程并报出卡在哪（规则 4）。
pub fn read_line_timeout(
    what: &str,
    child: &mut Child,
    reader_slot: &mut Option<BufReader<ChildStdout>>,
    limit: Duration,
) -> String {
    let mut reader = reader_slot.take().expect("daemon stdout alive");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let res = reader.read_line(&mut line).map(|n| (n, line));
        let _ = tx.send((reader, res));
    });
    match rx.recv_timeout(limit) {
        Ok((reader, Ok((n, line)))) => {
            *reader_slot = Some(reader);
            if n == 0 {
                let status = child.try_wait().ok().flatten();
                let stderr = drain_stderr(child);
                panic!("子进程提前退出（{what}，status={status:?}）\nstderr:\n{stderr}");
            }
            line
        }
        Ok((reader, Err(e))) => {
            *reader_slot = Some(reader);
            let stderr = drain_stderr(child);
            panic!("读取子进程输出失败（{what}）：{e}\nstderr:\n{stderr}");
        }
        Err(_) => {
            let pid = child.id();
            let _ = child.kill();
            let _ = child.wait();
            let stderr = drain_stderr(child);
            panic!("等了 {limit:?} 仍未读到输出，已杀掉（pid={pid}）：{what}\nstderr:\n{stderr}");
        }
    }
}

fn drain_stderr(child: &mut Child) -> String {
    let Some(mut err) = child.stderr.take() else {
        return String::new();
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err.read_to_end(&mut buf);
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default()
}

/// 清理路径（`Drop`）专用：不 panic，超时则杀掉子进程并返回 `None`（规则 4）。
pub fn try_output_timeout(cmd: &mut Command, limit: Duration) -> Option<Output> {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take().map(|mut p| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = p.read_to_end(&mut b);
            b
        })
    });
    let stderr = child.stderr.take().map(|mut p| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = p.read_to_end(&mut b);
            b
        })
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some(Output {
        status,
        stdout: stdout.and_then(|h| h.join().ok()).unwrap_or_default(),
        stderr: stderr.and_then(|h| h.join().ok()).unwrap_or_default(),
    })
}
