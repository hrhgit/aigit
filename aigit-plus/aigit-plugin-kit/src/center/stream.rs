//! 流式 `aigit request --stream`：一句请求一行写进去，一行回答读回来，整批只起一个 aigit。

use super::{Refused, checked};
use crate::{Error, Result};
use serde_json::Value;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// 流式 `aigit request --stream` 中断的位置：区分“发出前流已死”和“发出后读回答时断”，
/// 方便调用方决定能否安全重开并重试（例如非幂等写发出后断流不可盲目重试）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamBreak {
    BeforeSend(String),
    AfterSend(String),
}

impl StreamBreak {
    pub fn into_message(self) -> String {
        match self {
            StreamBreak::BeforeSend(m) | StreamBreak::AfterSend(m) => m,
        }
    }
}

impl std::fmt::Display for StreamBreak {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamBreak::BeforeSend(m) | StreamBreak::AfterSend(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for StreamBreak {}

/// 子进程 stderr 尾缓冲上限（4 KiB），排空管道防阻塞并在断流时保留崩溃诊断。
const STREAM_STDERR_CAP: usize = 4096;

#[derive(Default)]
struct StderrState {
    bytes: Vec<u8>,
    done: bool,
}

/// 一个开着的 `aigit request --stream`：一句请求一行写进去，一行回答读回来，整批只起
/// 一个 aigit。丢掉它就关上输入输出并限时等子进程退出，超时强杀。
pub struct Stream {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
    stderr: Arc<(Mutex<StderrState>, Condvar)>,
}

impl Stream {
    /// 在 `cwd` 里开一个（使用默认的 `aigit` 和清理过的环境）。
    pub fn open(cwd: &Path) -> Result<Self> {
        let mut cmd = crate::aigit::command(cwd);
        cmd.args(["request", "--stream"]);
        Self::open_command(cmd)
    }

    /// 在 `cwd` 里开一个，允许指定 `aigit` 路径（`None` 用默认 `aigit::exe()`）和附加环境变量。
    /// 启动前会先清理 `LOCATION_VARS` 与 `HOOK_ENV_VARS`，再施加 `envs`。
    pub fn open_with(cwd: &Path, exe: Option<&OsStr>, envs: &[(&str, &OsStr)]) -> Result<Self> {
        let exe = exe
            .map(std::ffi::OsString::from)
            .unwrap_or_else(crate::aigit::exe);
        let mut cmd = Command::new(exe);
        cmd.args(["request", "--stream"]).current_dir(cwd);
        crate::aigit::clear_detached_env(&mut cmd);
        cmd.envs(envs.iter().copied());
        Self::open_command(cmd)
    }

    /// 用调用方构造好的 `Command`（已带参数、工作目录与环境）拉起一条请求流。
    pub fn open_command(mut cmd: Command) -> Result<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::new("aigit", format!("没能运行 aigit request --stream：{e}")))?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let stderr = Arc::new((Mutex::new(StderrState::default()), Condvar::new()));
        if let Some(mut err_pipe) = child.stderr.take() {
            let shared = Arc::clone(&stderr);
            std::thread::spawn(move || {
                let mut chunk = [0u8; 1024];
                loop {
                    match err_pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                            st.bytes.extend_from_slice(&chunk[..n]);
                            if st.bytes.len() > STREAM_STDERR_CAP {
                                let drop_n = st.bytes.len() - STREAM_STDERR_CAP;
                                st.bytes.drain(..drop_n);
                            }
                        }
                    }
                }
                let mut st = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                st.done = true;
                shared.1.notify_all();
            });
        }
        Ok(Self {
            child,
            input: Some(input),
            output: Some(output),
            stderr,
        })
    }

    /// 当前子进程的 PID。
    pub fn pid(&self) -> u32 {
        self.child.id()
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

    /// 写一句请求、读一行原始 JSON 对象回答：原样保留 `ok: false`、精确 `error` 与 `data`
    /// （业务拒绝仍是 `Ok(v)`，不断流）；仅在进程已退出、写入或读回异常时返回 `Err(StreamBreak)`。
    pub fn raw_ask(&mut self, req: &Value) -> std::result::Result<Value, StreamBreak> {
        if let Ok(Some(status)) = self.child.try_wait() {
            return Err(StreamBreak::BeforeSend(
                self.with_stderr(format!("aigit request --stream 已退出（{status}）")),
            ));
        }
        let Some(input) = self.input.as_mut() else {
            return Err(StreamBreak::BeforeSend(
                "aigit request --stream 已经关闭".into(),
            ));
        };
        let mut buf = serde_json::to_vec(req)
            .map_err(|e| StreamBreak::BeforeSend(format!("序列化请求失败：{e}")))?;
        buf.push(b'\n');
        if let Err(e) = input.write_all(&buf).and_then(|_| input.flush()) {
            return Err(StreamBreak::BeforeSend(
                self.with_stderr(format!("写入 aigit request --stream 失败：{e}")),
            ));
        }
        let Some(output) = self.output.as_mut() else {
            return Err(StreamBreak::AfterSend(
                "aigit request --stream 输出已关闭".into(),
            ));
        };
        let mut line = String::new();
        match output.read_line(&mut line) {
            Ok(0) => Err(StreamBreak::AfterSend(
                self.with_stderr("aigit request --stream 提前结束了".into()),
            )),
            Ok(_) => match serde_json::from_str::<Value>(&line) {
                Ok(v) if v.is_object() => Ok(v),
                Ok(_) => Err(StreamBreak::AfterSend(
                    self.with_stderr("aigit request --stream 返回的不是 JSON 对象".into()),
                )),
                Err(e) => Err(StreamBreak::AfterSend(
                    self.with_stderr(format!("aigit request --stream 返回了非法 JSON：{e}")),
                )),
            },
            Err(e) => Err(StreamBreak::AfterSend(
                self.with_stderr(format!("读取 aigit request --stream 失败：{e}")),
            )),
        }
    }

    /// 问一句，区分成功（`Ok(Ok(v))`）、中心业务拒绝（`Ok(Err(Refused))`，保留原始错误码和 `data`）
    /// 与流中断（`Err`）。
    pub fn answer(&mut self, req: &Value) -> Result<std::result::Result<Value, Refused>> {
        let said = self
            .raw_ask(req)
            .map_err(|b| Error::new("aigit", b.into_message()))?;
        if let Some(refused) = Refused::from_value(&said) {
            return Ok(Err(refused));
        }
        checked(said, "aigit request --stream", &[]).map(Ok)
    }

    /// 问一句，等它的回答。回答说 `ok: false` 时折成 `Error`；流断了也是错误，之后别再用它。
    pub fn ask(&mut self, req: &Value) -> Result<Value> {
        let said = self
            .raw_ask(req)
            .map_err(|b| Error::new("aigit", b.into_message()))?;
        checked(said, "aigit request --stream", &[])
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // 先关 stdin 和 stdout 再等子进程，避免子进程写满 stdout 管道死锁；超时强杀。
        drop(self.input.take());
        drop(self.output.take());
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
