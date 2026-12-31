//! 流式 `aigit request --stream`：一句请求一行写进去，一行回答读回来，整批只起一个 aigit。

use super::{Refused, StderrTail, checked};
use crate::{Error, Result};
use serde_json::Value;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

/// 内核只读请求名清单（与 `aigit-core::request::dispatch::execute_read` 一致）。
pub const READ_ONLY_KERNEL_OPS: &[&str] = &["main", "changes", "events", "queue", "merge"];

/// 请求发出后若流中断，能否在重开流后安全重发：
/// 只读内核操作（[`READ_ONLY_KERNEL_OPS`]），或带 `expect.queued: false` 的 `close`。
pub fn can_retry_after_send(req: &Value) -> bool {
    let op = req["op"].as_str().unwrap_or("");
    READ_ONLY_KERNEL_OPS.contains(&op)
        || (op == "close" && req["expect"]["queued"].as_bool() == Some(false))
}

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

/// 一个开着的 `aigit request --stream`：一句请求一行写进去，一行回答读回来，整批只起
/// 一个 aigit。丢掉它就关上输入输出并限时等子进程退出，超时强杀。
pub struct Stream {
    child: Child,
    input: Option<ChildStdin>,
    output: Option<BufReader<ChildStdout>>,
    stderr: StderrTail,
}

#[derive(Clone, Copy)]
pub(super) enum Retry {
    Explicit,
    ReadOnly,
}

impl Stream {
    pub(super) fn end_input(&mut self) {
        drop(self.input.take());
    }

    pub(super) fn wait(&mut self) {
        let _ = self.child.wait();
    }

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
        let stderr = match child.stderr.take() {
            Some(err_pipe) => StderrTail::spawn(err_pipe),
            None => StderrTail::empty(),
        };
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

    fn with_stderr(&self, base: String) -> String {
        self.stderr.attach(base)
    }

    /// 写一句请求、读一行原始 JSON 对象回答：原样保留 `ok: false`、精确 `error` 与 `data`
    /// （业务拒绝仍是 `Ok(v)`，不断流）；仅在进程已退出、写入或读回异常时返回 `Err(StreamBreak)`。
    pub fn raw_ask(&mut self, req: &Value) -> std::result::Result<Value, StreamBreak> {
        self.exchange(req, Retry::Explicit)
    }

    fn exchange(&mut self, req: &Value, retry: Retry) -> std::result::Result<Value, StreamBreak> {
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
        let wire = super::with_protocol(req);
        let mut buf = serde_json::to_vec(&*wire)
            .map_err(|e| StreamBreak::BeforeSend(format!("序列化请求失败：{e}")))?;
        buf.push(b'\n');
        // write_all 不返回已写字节数；只有确认一字节都没发出时才能重发写请求。
        let mut sent = 0;
        while sent < buf.len() {
            let err = match input.write(&buf[sent..]) {
                Ok(0) => std::io::ErrorKind::WriteZero.into(),
                Ok(n) => {
                    sent += n;
                    continue;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => e,
            };
            let message = self.with_stderr(format!("写入 aigit request --stream 失败：{err}"));
            return Err(if sent == 0 {
                StreamBreak::BeforeSend(message)
            } else {
                StreamBreak::AfterSend(message)
            });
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
                Ok(v) if matches!(retry, Retry::Explicit) && v.is_object() => Ok(v),
                Ok(v) if line.ends_with('\n') && v["ok"].is_boolean() => Ok(v),
                Ok(_) => Err(StreamBreak::AfterSend(
                    self.with_stderr("aigit request --stream 没有返回完整的回答".into()),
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

    /// 在可复用的流槽位 `slot` 上发一句请求，断流时最多重开并重发一次：
    /// - 发出前断流（[`StreamBreak::BeforeSend`]）总是重开重发；
    /// - 发出后断流（[`StreamBreak::AfterSend`]）仅在 [`can_retry_after_send`] 为真时重开重发；
    /// - 准备重开前会先调 `before_reopen`，若返回 `Err(rejected)` 则直接返回该拒绝回答，不再重开。
    pub fn ask_with_reopen<F, C>(
        slot: &mut Option<Self>,
        req: &Value,
        mut open: F,
        before_reopen: C,
    ) -> Value
    where
        F: FnMut() -> Command,
        C: FnMut() -> std::result::Result<(), Value>,
    {
        match Self::raw_ask_reopen(
            slot,
            req,
            || Self::open_command(open()),
            before_reopen,
            Retry::Explicit,
        ) {
            Ok(v) | Err(ReopenError::Rejected(v)) => v,
            Err(ReopenError::Transport(e)) => e.to_json(),
        }
    }

    /// [`ask_with_reopen`](Self::ask_with_reopen) 的无回调简写（用于本机不需要重开校验的调用）。
    pub fn ask_reopen<F>(slot: &mut Option<Self>, req: &Value, open: F) -> Value
    where
        F: FnMut() -> Command,
    {
        Self::ask_with_reopen(slot, req, open, || Ok(()))
    }

    /// 在可复用的流槽位 `slot` 上发一句请求并按幂等规则自动重开重试一次：
    /// 区分成功（`Ok(Ok(v))`）、中心业务拒绝（`Ok(Err(Refused))`，保留原始错误码与 `data`）
    /// 与流中断/启动失败（`Err`）。
    pub fn answer_reopen<F>(
        slot: &mut Option<Self>,
        req: &Value,
        open: F,
    ) -> Result<std::result::Result<Value, Refused>>
    where
        F: FnMut() -> Result<Self>,
    {
        Self::answer_retry(slot, req, open, Retry::Explicit)
    }

    pub(super) fn answer_retry(
        slot: &mut Option<Self>,
        req: &Value,
        open: impl FnMut() -> Result<Self>,
        retry: Retry,
    ) -> Result<std::result::Result<Value, Refused>> {
        let said = match Self::raw_ask_reopen(slot, req, open, || Ok(()), retry) {
            Ok(v) => v,
            Err(ReopenError::Transport(e)) => return Err(e),
            Err(ReopenError::Rejected(_)) => unreachable!("before_reopen always succeeds"),
        };
        if let Some(refused) = Refused::from_value(&said) {
            return Ok(Err(refused));
        }
        checked(said, "aigit request --stream", &[]).map(Ok)
    }

    fn raw_ask_reopen<F, C>(
        slot: &mut Option<Self>,
        req: &Value,
        mut open: F,
        mut before_reopen: C,
        retry: Retry,
    ) -> std::result::Result<Value, ReopenError>
    where
        F: FnMut() -> Result<Self>,
        C: FnMut() -> std::result::Result<(), Value>,
    {
        for attempt in 0..2 {
            if attempt > 0
                && let Err(rejected) = before_reopen()
            {
                return Err(ReopenError::Rejected(rejected));
            }
            if slot.is_none() {
                *slot = Some(open().map_err(ReopenError::Transport)?);
            }
            match slot.as_mut().expect("opened").exchange(req, retry) {
                Ok(v) => return Ok(v),
                Err(StreamBreak::BeforeSend(why)) => {
                    *slot = None;
                    if attempt == 1 {
                        return Err(ReopenError::Transport(Error::new("aigit", why)));
                    }
                }
                Err(StreamBreak::AfterSend(why)) => {
                    *slot = None;
                    if matches!(retry, Retry::ReadOnly)
                        && !READ_ONLY_KERNEL_OPS.contains(&req["op"].as_str().unwrap_or(""))
                    {
                        return Err(ReopenError::Transport(Error::new(
                            "result_unknown",
                            format!("写请求已发出，结果未知：{why}"),
                        )));
                    }
                    if attempt == 0 && can_retry_after_send(req) {
                        continue;
                    }
                    return Err(ReopenError::Transport(Error::new("aigit", why)));
                }
            }
        }
        Err(ReopenError::Transport(Error::new(
            "aigit",
            "aigit request --stream 重开后仍中断",
        )))
    }
}

enum ReopenError {
    Transport(Error),
    Rejected(Value),
}

impl Drop for Stream {
    fn drop(&mut self) {
        // 先关 stdin 和 stdout 再等子进程，避免子进程写满 stdout 管道死锁；超时强杀。
        drop(self.input.take());
        drop(self.output.take());
        crate::util::reap_child(&mut self.child, Duration::from_millis(200));
    }
}
