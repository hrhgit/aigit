//! A single duplex exchange. Only the adapter renders the native response.
//! Receipt I/O is bounded and outside the critical section of every directory.

mod lookup;

use self::lookup::Resolvers;
use super::{process, selected};
use crate::contract::{
    CONTRACT_VERSION, HookInput, HostBinding, Moment, WakeCapabilities, WakeWitness,
};
use crate::core;
use aigit_host_kit::frame;
use aigit_host_kit::wire::{Ack, Lookup};
use aigit_plugin_kit::{fsutil, platform};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Event {
    // Explicit on the wire even if an in-process HookInput has a default.
    version: u32,
    caller_file: Option<platform::FileIdentity>,
    #[serde(default)]
    wake: WakeCapabilities,
    #[serde(default)]
    lookups: Vec<Lookup>,
    #[serde(flatten)]
    input: HookInput,
}

/// The CLI exits after this single exchange. A peer may keep either pipe
/// open without making progress. Never join a stuck pipe after the deadline.
fn timed<T: Send + 'static>(
    what: &'static str,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(work());
        })
        .map_err(|e| format!("{what}失败：{e}"))?;
    rx.recv_timeout(IO_TIMEOUT).map_err(|e| match e {
        mpsc::RecvTimeoutError::Timeout => {
            format!("{what}超时，请检查适配器是否写出完整一行并刷新")
        }
        mpsc::RecvTimeoutError::Disconnected => format!("{what}中断"),
    })?
}

fn read<T: DeserializeOwned + Send + 'static>(what: &'static str) -> Result<T, String> {
    timed(what, move || {
        frame::read_line(&mut io::stdin().lock(), what)
    })
}

enum ExchangeError {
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

fn write(value: Value) -> Result<(), ExchangeError> {
    let line = frame::encode_with_limit_error(&value, || "答复过长，请拆分消息".into())?;
    timed("向宿主写答复", move || {
        let mut output = io::stdout().lock();
        output
            .write_all(&line)
            .and_then(|()| output.flush())
            .map_err(|e| e.to_string())
    })
    .map_err(|_| ExchangeError::StdoutFailed)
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
    if matches!(frame.input.wake_witness, WakeWitness::Deferred { .. })
        && !frame.lookups.contains(&Lookup::WakeAddress)
    {
        return Err(
            "deferred 需要声明 lookups 中的 wake_address，或直接提供 address / keep".into(),
        );
    }
    Ok(())
}

fn exchange(args: &[String]) -> Result<(), ExchangeError> {
    process::check_nested("hook")?;
    let [id, caller] = args else {
        return Err(ExchangeError::Report(
            "用法：aigit-agent host hook <宿主名> <已登记的绝对路径>".into(),
        ));
    };
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut frame: Event = read("读取宿主事件")?;
    validate(&mut frame, id, &cwd)?;
    let repository = aigit_host_kit::hook_repository(&cwd, &frame.input.event).unwrap_or(cwd);
    let program = selected(&repository, id)?;
    if program.as_os_str() != Path::new(caller).as_os_str() {
        return Err(ExchangeError::Report(format!(
            "{id} 的调用程序与登记的绝对路径不一致，请检查安装"
        )));
    }
    let stamp = platform::file_stamp(&program)
        .ok_or_else(|| format!("无法确认宿主程序 {}", program.display()))?;
    if frame.caller_file.is_some_and(|file| file != stamp.id) {
        return Err(ExchangeError::Report(format!(
            "{id} 调用期间宿主程序已切换，待办已保留，请从当前版本重新开始会话"
        )));
    }
    let binding = HostBinding {
        program,
        stamp,
        wake: frame.wake,
    };
    let resolvers = Resolvers::new(binding, &frame.lookups, id, &repository);
    let decision = core::delivery::receipt::decide_bound(&frame.input, &resolvers);
    if resolvers.output_failed() {
        return Err(ExchangeError::StdoutFailed);
    }
    let (reply, receipt) = decision?;
    write(json!({"version":CONTRACT_VERSION,"ok":true,"reply":reply,"ack":receipt.is_some()}))?;
    if let Some(receipt) = receipt {
        let ack: Ack = read("读取宿主回执")?;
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
        write(json!({"version":CONTRACT_VERSION,"ok":true,"confirmed":confirmed}))?;
    }
    Ok(())
}

pub fn serve(args: &[String]) -> i32 {
    match exchange(args) {
        Ok(()) => 0,
        Err(ExchangeError::Report(message)) => {
            let _ = write(json!({"version":CONTRACT_VERSION,"ok":false,"message":message}));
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
        match write(json!({"text": huge})) {
            Err(ExchangeError::Report(msg)) => assert_eq!(msg, "答复过长，请拆分消息"),
            Err(ExchangeError::StdoutFailed) => panic!("oversized reply must report before stdout"),
            Ok(()) => panic!("oversized reply must be rejected"),
        }
    }
}
