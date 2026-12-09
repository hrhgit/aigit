//! 真的连接：起一个进程（本机路径的远端直接起 `aigit-upstream serve`，ssh 的远端
//! 经 `aigit-upstream.ssh` 去服务器上起），按行和它说话。git 对象用 git 自己的
//! 推送和拉取，走同一个远端。
//!
//! 管道捕获子进程最后 4 KiB 的 stderr；读到非 JSON 行或 `re` 不匹配的帧立刻以
//! [`LinkError::Protocol`] 失败并附上 stderr；每次调用只有一个 [`PipeLink::timeout`]，
//! 覆盖连接、写、读全过程；`Drop` 关闭 stdin/stdout 并经 `kit::util::reap_child` 回收子进程。

use crate::config::{Config, Where, remote_where, sq};
use crate::db::truncate_utf8;
use crate::link::{Link, LinkError, LinkResult};
use crate::run::Runner;
use crate::{Result, platform};
use aigit_plugin_kit::git::Git;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const PIPE_STDERR_CAP: usize = 4096;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct StderrState {
    bytes: Vec<u8>,
    done: bool,
}

enum PipeFrame {
    Json(Value),
    NonJson(String),
    ReadErr(String),
}

type WriteReq = (Vec<u8>, Sender<io::Result<()>>);

pub struct PipeLink {
    child: Child,
    write_tx: Option<Sender<WriteReq>>,
    rx: Option<Receiver<PipeFrame>>,
    stderr: Arc<(Mutex<StderrState>, Condvar)>,
    next: i64,
    pushes: Vec<Value>,
    /// 单次调用超时：连接、写、读全算在内。
    pub timeout: Duration,
    timed_out_write: bool,
    local: Runner,
    remote: String,
}

/// 起服务器那一端的命令。
fn serve_command(git: &Git, config: &Config) -> Result<Command> {
    let remote = config.remote()?;
    Ok(match remote_where(git, remote)? {
        Where::Local(path) => {
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.arg("serve").arg(path);
            cmd
        }
        Where::Ssh { host, port, path } => {
            let remote_cmd = format!("aigit-upstream serve {}", sq(&path));
            let mut args = vec![];
            if let Some(p) = &port {
                args.extend(["-p", p.as_str()]);
            }
            args.extend([host.as_str(), remote_cmd.as_str()]);
            platform::shell_command(&config.ssh, &args)
        }
    })
}

fn spawn_stderr_reader(
    mut err_pipe: impl Read + Send + 'static,
) -> Arc<(Mutex<StderrState>, Condvar)> {
    let stderr = Arc::new((Mutex::new(StderrState::default()), Condvar::new()));
    let shared = Arc::clone(&stderr);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 1024];
        loop {
            match err_pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.bytes.extend_from_slice(&chunk[..n]);
                    if st.bytes.len() > PIPE_STDERR_CAP {
                        let drop_n = st.bytes.len() - PIPE_STDERR_CAP;
                        st.bytes.drain(..drop_n);
                    }
                }
            }
        }
        let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
        st.done = true;
        shared.1.notify_all();
    });
    stderr
}

fn spawn_writer(mut stdin: impl Write + Send + 'static) -> Sender<WriteReq> {
    let (tx, rx) = channel::<WriteReq>();
    std::thread::spawn(move || {
        while let Ok((buf, ack)) = rx.recv() {
            let res = stdin.write_all(&buf).and_then(|_| stdin.flush());
            let failed = res.is_err();
            let _ = ack.send(res);
            if failed {
                break;
            }
        }
    });
    tx
}

fn spawn_reader(stdout: impl Read + Send + 'static) -> Receiver<PipeFrame> {
    let (tx, rx) = channel::<PipeFrame>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let frame = match serde_json::from_str::<Value>(trimmed) {
                        Ok(v) => PipeFrame::Json(v),
                        Err(_) => PipeFrame::NonJson(trimmed.to_string()),
                    };
                    if tx.send(frame).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(PipeFrame::ReadErr(e.to_string()));
                    break;
                }
            }
        }
    });
    rx
}

impl PipeLink {
    pub fn connect(git: &Git, config: &Config) -> Result<Self> {
        Self::connect_with_timeout(git, config, DEFAULT_TIMEOUT)
    }

    pub fn connect_with_timeout(git: &Git, config: &Config, timeout: Duration) -> Result<Self> {
        let mut cmd = serve_command(git, config)?;
        cmd.current_dir(&git.common_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        aigit_plugin_kit::aigit::clear_detached_env(&mut cmd);
        let mut child = cmd
            .spawn()
            .map_err(|e| crate::Error::new("offline", format!("起不来连服务器的程序：{e}")))?;
        let write_tx = spawn_writer(child.stdin.take().expect("piped stdin"));
        let rx = spawn_reader(child.stdout.take().expect("piped stdout"));
        let stderr = spawn_stderr_reader(child.stderr.take().expect("piped stderr"));
        let mut local = Runner::new(&git.common_dir);
        if config.ssh != "ssh" {
            local
                .envs
                .push(("GIT_SSH_COMMAND".to_string(), config.ssh.clone()));
        }
        Ok(Self {
            child,
            write_tx: Some(write_tx),
            rx: Some(rx),
            stderr,
            next: 1,
            pushes: vec![],
            timeout,
            timed_out_write: false,
            local,
            remote: config.remote()?.to_string(),
        })
    }

    fn stderr_hint(&self) -> String {
        let (lock, cvar) = &*self.stderr;
        let deadline = Instant::now() + Duration::from_millis(50);
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !st.done {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (guard, res) = cvar
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner());
            st = guard;
            if res.timed_out() {
                break;
            }
        }
        String::from_utf8_lossy(&st.bytes).trim().to_string()
    }

    fn with_stderr(&self, base: String) -> String {
        let hint = self.stderr_hint();
        if hint.is_empty() {
            base
        } else {
            format!("{base}：{hint}")
        }
    }

    /// 保留满足 `keep` 的未消费推送（同步完成后丢掉已被本次读过的旧事件或旧信箱提示）。
    pub fn retain_pushes(&mut self, mut keep: impl FnMut(&Value) -> bool) {
        self.pushes.retain(|p| keep(p));
    }

    /// 等服务器推下来的东西，最多等 `d`。有了是 `true`。
    pub fn wait_push(&mut self, d: Duration) -> LinkResult<bool> {
        if !self.pushes.is_empty() {
            return Ok(true);
        }
        let Some(rx) = self.rx.as_ref() else {
            return Err(LinkError::Down("连接已关闭".into()));
        };
        match rx.recv_timeout(d) {
            Ok(PipeFrame::Json(v)) if v.get("push").is_some() => {
                self.pushes.push(v);
                Ok(true)
            }
            Ok(PipeFrame::Json(v)) => Err(LinkError::Protocol(
                self.with_stderr(format!("空闲等待推送时收到非推送帧：{v}")),
            )),
            Ok(PipeFrame::NonJson(line)) => {
                let (preview, _) = truncate_utf8(&line, 256);
                Err(LinkError::Protocol(self.with_stderr(format!(
                    "服务器返回了不是 JSON 的行：{preview}"
                ))))
            }
            Ok(PipeFrame::ReadErr(why)) => Err(LinkError::Down(self.with_stderr(why))),
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => Err(LinkError::Down(
                self.with_stderr("服务器那一端退出了".into()),
            )),
        }
    }

    fn write_frame(&mut self, buf: Vec<u8>, deadline: Instant) -> LinkResult<()> {
        let tx = self
            .write_tx
            .as_ref()
            .ok_or_else(|| LinkError::Down("连接已关闭".into()))?;
        let (ack_tx, ack_rx) = channel();
        tx.send((buf, ack_tx))
            .map_err(|_| LinkError::Down(self.with_stderr("写入管道已断开".into())))?;
        let left = deadline.saturating_duration_since(Instant::now());
        match ack_rx.recv_timeout(left) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(LinkError::Down(self.with_stderr(e.to_string()))),
            Err(RecvTimeoutError::Timeout) => {
                self.timed_out_write = true;
                Err(LinkError::Timeout)
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(LinkError::Down(self.with_stderr("写入管道已断开".into())))
            }
        }
    }

    fn git(&self, args: Vec<String>) -> LinkResult<()> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = self
            .local
            .git(&args)
            .map_err(|e| LinkError::Down(e.message))?;
        if out.code != 0 {
            return Err(LinkError::Down(format!(
                "git {} 失败：{}",
                args[0],
                out.stderr.trim()
            )));
        }
        Ok(())
    }
}

impl Drop for PipeLink {
    fn drop(&mut self) {
        // 先关 stdin 和 stdout（停写线程和读通道），再用 kit::util::reap_child 限时回收子进程。
        drop(self.write_tx.take());
        drop(self.rx.take());
        let grace = if self.timed_out_write {
            Duration::ZERO
        } else {
            Duration::from_millis(200)
        };
        aigit_plugin_kit::util::reap_child(&mut self.child, grace);
    }
}

impl Link for PipeLink {
    fn call(&mut self, mut req: Value) -> LinkResult<Value> {
        let deadline = Instant::now() + self.timeout;
        let id = self.next;
        self.next += 1;
        req["call"] = json!(id);
        let mut buf = serde_json::to_vec(&req).map_err(|e| LinkError::Down(e.to_string()))?;
        buf.push(b'\n');
        self.write_frame(buf, deadline)?;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = {
                let Some(rx) = self.rx.as_ref() else {
                    return Err(LinkError::Down("连接已关闭".into()));
                };
                rx.recv_timeout(left)
            };
            match frame {
                Ok(PipeFrame::Json(v)) if v.get("push").is_some() => self.pushes.push(v),
                Ok(PipeFrame::Json(mut v)) if v.is_object() && v["re"] == json!(id) => {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("re");
                    }
                    return Ok(v);
                }
                Ok(PipeFrame::Json(v)) => {
                    return Err(LinkError::Protocol(self.with_stderr(format!(
                        "服务器返回了不匹配的响应帧（期望 re={id}）：{v}"
                    ))));
                }
                Ok(PipeFrame::NonJson(line)) => {
                    let (preview, _) = truncate_utf8(&line, 256);
                    return Err(LinkError::Protocol(
                        self.with_stderr(format!("服务器返回了不是 JSON 的行：{preview}")),
                    ));
                }
                Ok(PipeFrame::ReadErr(why)) => {
                    return Err(LinkError::Down(self.with_stderr(why)));
                }
                Err(RecvTimeoutError::Timeout) => return Err(LinkError::Timeout),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(LinkError::Down(
                        self.with_stderr("服务器那一端退出了".into()),
                    ));
                }
            }
        }
    }

    fn pushes(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.pushes)
    }

    fn push(&mut self, refspecs: &[String]) -> LinkResult<()> {
        if refspecs.is_empty() {
            return Ok(());
        }
        let mut args = vec!["push".to_string(), "-q".to_string(), self.remote.clone()];
        args.extend(refspecs.iter().cloned());
        self.git(args)
    }

    fn fetch(&mut self, refspecs: &[String]) -> LinkResult<()> {
        if refspecs.is_empty() {
            return Ok(());
        }
        let mut args = vec![
            "fetch".into(),
            "-q".into(),
            "--no-tags".into(),
            self.remote.clone(),
        ];
        args.extend(refspecs.iter().cloned());
        self.git(args)
    }
}
