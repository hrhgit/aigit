//! Exercise the same native adapter over v1 before switching the marketplace.
//! Run only in a test repository with `claude-code` registered to this binary.

use aigit_host_claude::Claude;
use aigit_host_kit::{
    contract::{
        CONTRACT_VERSION, HookEvent, HookInput, Host, Lineage, Output, Reply, WakeCapabilities,
    },
    frame, native,
    wire::{Ack, Lookup, WakeRequest, WakeResponse},
};
use aigit_plugin_kit::platform;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const ID: &str = "claude-code";

fn send(output: &mut impl Write, msg: &impl Serialize) -> Result<(), String> {
    output
        .write_all(&frame::encode(msg)?)
        .and_then(|()| output.flush())
        .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
struct Response {
    version: u32,
    ok: bool,
    lookup: Option<Lookup>,
    reply: Option<Reply>,
    ack: Option<bool>,
    confirmed: Option<bool>,
    message: Option<String>,
}

#[derive(Serialize)]
struct Request {
    #[serde(flatten)]
    facts: HookInput,
    wake: WakeCapabilities,
    lookups: &'static [Lookup],
}

fn receive(input: &mut impl BufRead) -> Result<Response, String> {
    let frame: Response = frame::read_line(input, "读取底座回复")?;
    if frame.version != CONTRACT_VERSION {
        return Err("底座协议版本不匹配".into());
    }
    if !frame.ok {
        return Err(frame.message.unwrap_or_else(|| "底座拒绝了请求".into()));
    }
    Ok(frame)
}

fn exchange(
    event: &HookEvent,
    input: &mut impl BufRead,
    output: &mut impl Write,
    native_out: &mut impl Write,
) -> Result<(), String> {
    let mut facts = Claude.normalize(event);
    facts.event.host = ID.into();
    let request = Request {
        facts,
        wake: WakeCapabilities {
            can_wake: Claude.can_wake(),
            checks_idle: Claude.wake_checks_idle(),
        },
        lookups: if event.subagent.is_some() {
            &[Lookup::Lineage]
        } else {
            &[]
        },
    };
    send(output, &request)?;
    let mut message = receive(input)?;
    if let Some(lookup) = message.lookup {
        if !request.lookups.contains(&lookup)
            || message.reply.is_some()
            || message.ack.is_some()
            || message.confirmed.is_some()
        {
            return Err("底座请求了本次未提供的查询或混入回复".into());
        }
        let result = Claude
            .resolve_lineage(event)
            .and_then(|(parent, parent_is_root)| {
                (parent.is_some() || parent_is_root).then_some(Lineage {
                    parent,
                    parent_is_root,
                })
            });
        send(
            output,
            &json!({"version": CONTRACT_VERSION, "lookup": lookup, "result": result}),
        )?;
        message = receive(input)?;
    }
    let (None, None, Some(reply), Some(ack)) = (
        message.lookup,
        message.confirmed,
        message.reply,
        message.ack,
    ) else {
        return Err("底座没有返回完整的回复".into());
    };
    if !request.facts.replies.allows(&reply) || (ack && matches!(reply.non_empty(), Reply::Nothing))
    {
        return Err("本次调用无法交付底座回复".into());
    }
    let rendered = Claude.render(event, &reply);
    let written = native_out
        .write_all(rendered.stdout.as_bytes())
        .and_then(|()| native_out.flush());
    if ack {
        send(
            output,
            &Ack {
                version: CONTRACT_VERSION,
                written: written.is_ok() && !rendered.stdout.is_empty(),
            },
        )?;
        let result = receive(input)?;
        if result.confirmed.is_none()
            || result.lookup.is_some()
            || result.reply.is_some()
            || result.ack.is_some()
        {
            return Err("无法核对写出回执".into());
        }
        // A newer session or a replacement note can legitimately invalidate this receipt.
    }
    written.map_err(|e| format!("原生输出写入失败：{e}"))
}

fn hook(name: Option<&str>, raw: &[u8]) -> Result<i32, String> {
    let event = match native::parse(&Claude, name, raw, true) {
        Ok(event) => event,
        Err(Output {
            code,
            stdout,
            stderr,
        }) => {
            io::stdout()
                .write_all(stdout.as_bytes())
                .map_err(|e| e.to_string())?;
            eprint!("{stderr}");
            return Ok(code);
        }
    };
    let program = platform::invoked_exe().map_err(|e| e.to_string())?;
    // The parity runner supplies an absolute path. For a Cargo example the
    // matching base is one level above target/<profile>/examples/.
    let base = match std::env::var_os("AIGIT_AGENT_BIN") {
        Some(path) => PathBuf::from(path),
        None => program
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| platform::find_in_dir(p, "aigit-agent"))
            .ok_or("请用 AIGIT_AGENT_BIN 指定配套的底座程序")?,
    };
    if !base.is_absolute() {
        return Err("AIGIT_AGENT_BIN 需要绝对路径".into());
    }
    let mut child = Command::new(base)
        .args(["host", "hook", ID])
        .arg(program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动底座失败：{e}"))?;
    let result = exchange(
        &event,
        &mut BufReader::new(child.stdout.take().unwrap()),
        &mut child.stdin.take().unwrap(),
        &mut io::stdout().lock(),
    );
    let status = child.wait().map_err(|e| e.to_string())?;
    result?;
    if !status.success() {
        return Err(format!("底座异常退出：{status}"));
    }
    Ok(0)
}

fn run() -> Result<i32, String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("hook") if args.len() <= 2 => {
            let mut raw = Vec::new();
            io::stdin()
                .read_to_end(&mut raw)
                .map_err(|e| e.to_string())?;
            hook(args.get(1).map(String::as_str), &raw)
        }
        Some("wake") if args.len() == 1 => {
            let request: WakeRequest = frame::read_line(&mut io::stdin().lock(), "读取叫醒请求")?;
            if request.version != CONTRACT_VERSION || request.id != ID {
                return Err("叫醒请求的宿主名或版本不匹配".into());
            }
            let result = aigit_host_claude::wake(
                &request.session,
                request.address.as_deref(),
                &request.text,
            );
            send(
                &mut io::stdout().lock(),
                &WakeResponse::new(ID, result.into()),
            )?;
            Ok(0)
        }
        _ => Err("用法：claude-code hook [事件] | wake".into()),
    }
}

fn main() {
    std::process::exit(run().unwrap_or_else(|e| {
        eprintln!("{ID}: {e}");
        1
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn prompt() -> HookEvent {
        Claude
            .parse(
                Some("UserPromptSubmit"),
                &json!({"session_id":"s", "prompt":"private"}),
            )
            .unwrap()
            .unwrap()
    }

    #[test]
    fn confirm_only_after_the_host_accepts_a_flushed_reply() {
        struct BrokenFlush;
        impl Write for BrokenFlush {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        for written in [true, false] {
            let mut input = concat!(
                "{\"version\":1,\"ok\":true,\"reply\":{\"kind\":\"context\",\"text\":\"todo\"},\"ack\":true}\n",
                "{\"version\":1,\"ok\":true,\"confirmed\":false}\n"
            ).as_bytes();
            let mut wire = Vec::new();
            let mut native = Vec::new();
            let result = if written {
                exchange(&prompt(), &mut input, &mut wire, &mut native)
            } else {
                exchange(&prompt(), &mut input, &mut wire, &mut BrokenFlush)
            };
            assert_eq!(result.is_ok(), written);
            let mut frames = wire.as_slice();
            let request: Value = frame::read_line(&mut frames, "request").unwrap();
            assert_eq!(request["event"]["host"], ID);
            assert!(request["event"]["raw"].is_null());
            let ack: Ack = frame::read_line(&mut frames, "ack").unwrap();
            assert_eq!(ack.written, written);
            assert!(frames.is_empty() && input.is_empty());
        }
    }

    #[test]
    fn unexpected_or_mixed_frames_never_produce_native_output() {
        for response in [
            json!({"version":1, "ok":true, "lookup":"lineage"}),
            json!({"version":1, "ok":true, "reply":{"kind":"deny","reason":"x"},"ack":true}),
            json!({"version":1, "ok":true, "reply":{"kind":"nothing"},"ack":true}),
            json!({"version":1, "ok":true, "reply":{"kind":"context","text":"x"},"confirmed":true,"ack":true}),
        ] {
            let mut output = Vec::new();
            let mut wire = Vec::new();
            let bytes = frame::encode(&response).unwrap();
            assert!(exchange(&prompt(), &mut bytes.as_slice(), &mut wire, &mut output).is_err());
            assert!(output.is_empty());
            assert_eq!(wire.iter().filter(|&&b| b == b'\n').count(), 1);
        }
    }
}
