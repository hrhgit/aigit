//! A single duplex exchange. Only the adapter renders the native response.
//! Receipt I/O is bounded and outside the critical section of every directory.

use super::{process, selected};
use crate::contract::{
    CONTRACT_VERSION, HookInput, HookResolvers, HostBinding, Moment, WakeCapabilities, WakeWitness,
};
use crate::core;
use aigit_plugin_kit::{fsutil, platform};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use super::process::MAX_FRAME;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Event {
    // Explicit on the wire even if an in-process HookInput has a default.
    version: u32,
    #[serde(default)]
    wake: WakeCapabilities,
    #[serde(flatten)]
    input: HookInput,
}

#[derive(Deserialize)]
struct Ack {
    version: u32,
    written: bool,
}

impl HookResolvers for HostBinding {
    fn binding(&self) -> Option<&HostBinding> {
        Some(self)
    }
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

fn read<T: DeserializeOwned>(what: &'static str) -> Result<T, String> {
    let bytes = timed(what, move || {
        let mut line = Vec::new();
        io::stdin()
            .lock()
            .take((MAX_FRAME + 1) as u64)
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("{what}失败：{e}"))?;
        if line.len() > MAX_FRAME {
            return Err(format!("{what}超过 {MAX_FRAME} 字节"));
        }
        if !line.ends_with(b"\n") {
            return Err(format!("{what}缺少完整的 JSON 行"));
        }
        Ok(line)
    })?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{what}格式错误：{e}"))
}

fn write(value: Value) -> Result<(), String> {
    let mut line = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
    line.push(b'\n');
    if line.len() > MAX_FRAME {
        return Err("答复过长，请拆分消息".into());
    }
    timed("向宿主写答复", move || {
        let mut output = io::stdout().lock();
        output
            .write_all(&line)
            .and_then(|()| output.flush())
            .map_err(|e| e.to_string())
    })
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
    if matches!(frame.input.wake_witness, WakeWitness::Deferred { .. }) {
        return Err("外部宿主请直接提供 wake_witness.address，或使用 keep".into());
    }
    Ok(())
}

fn exchange(args: &[String]) -> Result<(), String> {
    process::check_nested("hook")?;
    let [id, caller] = args else {
        return Err("用法：aigit-agent host hook <宿主名> <已登记的绝对路径>".into());
    };
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut frame: Event = read("读取宿主事件")?;
    validate(&mut frame, id, &cwd)?;
    let program = selected(&cwd, id)?;
    if program.as_os_str() != Path::new(caller).as_os_str() {
        return Err(format!("{id} 的调用程序与登记的绝对路径不一致，请检查安装"));
    }
    let stamp = platform::file_stamp(&program)
        .ok_or_else(|| format!("无法确认宿主程序 {}", program.display()))?;
    let binding = HostBinding {
        program,
        stamp,
        wake: frame.wake,
    };
    let (reply, receipt) = core::receipt::decide_bound(&frame.input, &binding)?;
    write(json!({"version":CONTRACT_VERSION,"ok":true,"reply":reply,"ack":receipt.is_some()}))?;
    if let Some(receipt) = receipt {
        let ack: Ack = read("读取宿主回执")?;
        if ack.version != CONTRACT_VERSION {
            return Err("宿主回执的版本不匹配".into());
        }
        let confirmed = ack.written && receipt.confirm()?;
        write(json!({"version":CONTRACT_VERSION,"ok":true,"confirmed":confirmed}))?;
    }
    Ok(())
}

pub fn serve(args: &[String]) -> i32 {
    match exchange(args) {
        Ok(()) => 0,
        Err(message) => {
            let _ = write(json!({"version":CONTRACT_VERSION,"ok":false,"message":message}));
            1
        }
    }
}
