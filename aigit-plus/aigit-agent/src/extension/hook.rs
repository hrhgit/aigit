//! A single duplex exchange. Only the adapter renders the native response.
//! Receipt I/O is bounded and outside the critical section of every directory.

mod lookup;

use self::lookup::Resolvers;
use super::{process, selected_cached};
use crate::contract::{
    CONTRACT_VERSION, HookEvent, HookInput, HostBinding, Moment, WakeCapabilities, WakeWitness,
};
use crate::core;
use aigit_host_kit::frame;
use aigit_host_kit::wire::{Ack, Lookup};
use aigit_plugin_kit::fsutil;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::cell::Cell;
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Event {
    // Explicit on the wire even if an in-process HookInput has a default.
    version: u32,
    #[serde(default)]
    wake: WakeCapabilities,
    #[serde(default)]
    lookups: Vec<Lookup>,
    #[serde(flatten)]
    input: HookInput,
}

enum IoReq {
    Read {
        what: &'static str,
        reply: mpsc::SyncSender<Result<Vec<u8>, String>>,
    },
    Write {
        bytes: Vec<u8>,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
}

/// Half-duplex bounded I/O worker for a single hook exchange. Reuses one thread
/// across all alternating stdin reads and stdout writes; falls back to a one-off
/// writer only if a timed-out stdin read left the worker blocked on stdin.
pub(super) struct HookIo {
    tx: mpsc::SyncSender<IoReq>,
    busy: Cell<bool>,
}

impl HookIo {
    fn start() -> Result<Self, String> {
        let (tx, rx) = mpsc::sync_channel::<IoReq>(1);
        std::thread::Builder::new()
            .spawn(move || {
                while let Ok(req) = rx.recv() {
                    match req {
                        IoReq::Read { what, reply } => {
                            let res = frame::read_raw_line(&mut io::stdin().lock(), what);
                            let _ = reply.send(res);
                        }
                        IoReq::Write { bytes, reply } => {
                            let mut output = io::stdout().lock();
                            let res = output
                                .write_all(&bytes)
                                .and_then(|()| output.flush())
                                .map_err(|e| e.to_string());
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .map_err(|e| format!("启动宿主管道线程失败：{e}"))?;
        Ok(Self {
            tx,
            busy: Cell::new(false),
        })
    }

    pub(super) fn read<T: DeserializeOwned>(&self, what: &'static str) -> Result<T, String> {
        if self.busy.get() {
            return Err(format!("{what}中断"));
        }
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(IoReq::Read { what, reply })
            .map_err(|_| format!("{what}中断"))?;
        let line = match rx.recv_timeout(IO_TIMEOUT) {
            Ok(res) => res?,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.busy.set(true);
                return Err(format!("{what}超时，请检查适配器是否写出完整一行并刷新"));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.busy.set(true);
                return Err(format!("{what}中断"));
            }
        };
        frame::decode(&line).map_err(|e| format!("{what}格式无效：{e}"))
    }

    pub(super) fn write(&self, value: Value) -> Result<(), ExchangeError> {
        let line = encode_reply(&value)?;
        if self.busy.get() {
            return write_once_timed(line);
        }
        let (reply, rx) = mpsc::sync_channel(1);
        if self.tx.send(IoReq::Write { bytes: line, reply }).is_err() {
            self.busy.set(true);
            return Err(ExchangeError::StdoutFailed);
        }
        match rx.recv_timeout(IO_TIMEOUT) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(ExchangeError::StdoutFailed),
            Err(_) => {
                self.busy.set(true);
                Err(ExchangeError::StdoutFailed)
            }
        }
    }
}

fn encode_reply(value: &Value) -> Result<Vec<u8>, ExchangeError> {
    frame::encode_with_limit_error(value, || "答复过长，请拆分消息".into())
        .map_err(ExchangeError::Report)
}

fn write_once_timed(line: Vec<u8>) -> Result<(), ExchangeError> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let mut output = io::stdout().lock();
            let res = output
                .write_all(&line)
                .and_then(|()| output.flush())
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        })
        .map_err(|_| ExchangeError::StdoutFailed)?;
    match rx.recv_timeout(IO_TIMEOUT) {
        Ok(Ok(())) => Ok(()),
        _ => Err(ExchangeError::StdoutFailed),
    }
}

pub(super) enum ExchangeError {
    /// Stdout is clean or at a complete line boundary: emit a v1 error frame.
    Report(String),
    /// Writing to stdout failed or timed out: the pipe may hold a partial frame
    /// and the timed-out writer may still hold `stdout.lock()`, so exit 1
    /// immediately without attempting a second write.
    StdoutFailed,
}

impl From<String> for ExchangeError {
    fn from(message: String) -> Self {
        Self::Report(message)
    }
}

pub(super) fn same_program_path(expected: &Path, actual: &Path) -> bool {
    if expected.as_os_str() == actual.as_os_str() {
        return true;
    }
    match (
        std::fs::canonicalize(expected),
        std::fs::canonicalize(actual),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub(super) fn validate_event_fields(event: &HookEvent) -> Result<(), String> {
    if event
        .session
        .as_deref()
        .is_some_and(|s| s.trim().is_empty() || s.contains(['\n', '\r', '\0']))
    {
        return Err("无效的宿主会话号".into());
    }
    if matches!(event.moment, Moment::BeforeTool | Moment::AfterTool) && event.tool.is_none() {
        return Err("工具事件缺少 event.tool".into());
    }
    Ok(())
}

fn validate(frame: &mut Event, id: &str, cwd: &Path) -> Result<(), String> {
    if frame.version != CONTRACT_VERSION {
        return Err(format!(
            "不支持的宿主协议版本 {}，请使用 {CONTRACT_VERSION}",
            frame.version
        ));
    }
    let event = &mut frame.input.event;
    if event.host != id {
        return Err("事件的 event.host 与登记的宿主不一致".into());
    }
    if let Some(path) = &event.cwd
        && (!path.is_absolute() || !fsutil::same_dir(path, cwd))
    {
        return Err("事件的 cwd 必须与调用目录相同".into());
    }
    event.cwd = Some(cwd.to_path_buf());
    validate_event_fields(event)?;
    if matches!(frame.input.wake_witness, WakeWitness::Deferred { .. })
        && !frame.lookups.contains(&Lookup::WakeAddress)
    {
        return Err(
            "deferred 需要声明 lookups 中的 wake_address，或直接提供 address / keep".into(),
        );
    }
    Ok(())
}

fn exchange(args: &[String], io: &HookIo) -> Result<(), ExchangeError> {
    process::check_nested("hook")?;
    let [id, caller] = args else {
        return Err(ExchangeError::Report(
            "用法：aigit-agent host hook <宿主名> <已登记的绝对路径>".into(),
        ));
    };
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut frame: Event = io.read("读取宿主事件")?;
    validate(&mut frame, id, &cwd)?;
    let repository = aigit_host_kit::hook_repository(&cwd, &frame.input.event).unwrap_or(cwd);
    let program = selected_cached(&repository, id)?;
    if !same_program_path(&program, Path::new(caller)) {
        return Err(ExchangeError::Report(format!(
            "{id} 的调用程序与登记的绝对路径不一致，请检查安装"
        )));
    }
    let binding = HostBinding {
        version: frame.version,
        wake: frame.wake,
    };
    let resolvers = Resolvers::new(binding, &frame.lookups, io);
    let decision = core::delivery::receipt::decide_bound(&frame.input, &resolvers);
    if resolvers.output_failed() {
        return Err(ExchangeError::StdoutFailed);
    }
    let (reply, receipt) = decision?;
    io.write(json!({"version":CONTRACT_VERSION,"ok":true,"reply":reply,"ack":receipt.is_some()}))?;
    if let Some(receipt) = receipt {
        let ack: Ack = io.read("读取宿主回执")?;
        if ack.version != CONTRACT_VERSION {
            return Err(ExchangeError::Report("宿主回执的版本不匹配".into()));
        }
        let confirmed = if ack.written {
            receipt.confirm()?
        } else {
            // Release in-flight `Note::pending` before writing the confirmation
            // frame so a slow stdout pipe or immediate follow-up hook never sees
            // a stale pending lease.
            drop(receipt);
            false
        };
        io.write(json!({"version":CONTRACT_VERSION,"ok":true,"confirmed":confirmed}))?;
    }
    Ok(())
}

pub fn serve(args: &[String]) -> i32 {
    let io = match HookIo::start() {
        Ok(io) => io,
        Err(message) => {
            if let Ok(line) =
                encode_reply(&json!({"version":CONTRACT_VERSION,"ok":false,"message":message}))
            {
                let _ = write_once_timed(line);
            }
            return 1;
        }
    };
    match exchange(args, &io) {
        Ok(()) => 0,
        Err(ExchangeError::Report(message)) => {
            let _ = io.write(json!({"version":CONTRACT_VERSION,"ok":false,"message":message}));
            1
        }
        Err(ExchangeError::StdoutFailed) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_reply_reports_error_before_touching_stdout() {
        let huge = "x".repeat(frame::MAX_FRAME);
        match encode_reply(&json!({"text": huge})) {
            Err(ExchangeError::Report(msg)) => assert_eq!(msg, "答复过长，请拆分消息"),
            Err(ExchangeError::StdoutFailed) => panic!("oversized reply must report before stdout"),
            Ok(_) => panic!("oversized reply must be rejected"),
        }
    }
}
