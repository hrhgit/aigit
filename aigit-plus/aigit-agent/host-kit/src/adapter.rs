//! Common command-line entry point for standalone native host adapters.

use crate::{
    client,
    contract::{CONTRACT_VERSION, HookEvent, Host, Output, WakeCall},
    frame,
    launch::{LaunchError, LaunchFrame},
    native,
    quota::{QuotaFrame, StopReasonFrame},
    recent::{Activity, LogLookup, RecentFrame},
    replay,
    wire::{SteerResponse, WakeRequest, WakeResponse},
    wsl,
};
use aigit_plugin_kit::platform;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Optional in-process hook executor for bundled Rust adapters.
/// Returning `Ok(Some(code))` completes the hook without spawning `aigit-agent`;
/// returning `Ok(None)` falls back to the v1 wire protocol over `AIGIT_AGENT_BIN`.
pub type HookHandler = fn(&dyn Host, &HookEvent) -> Result<Option<i32>, HookError>;

#[derive(Debug)]
pub enum HookError {
    ClosedPipe(String),
    Failed(String),
}

impl From<String> for HookError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for HookError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

impl HookError {
    pub fn native_output(error: io::Error) -> Self {
        let message = format!("原生输出写入失败：{error}");
        if error.kind() == io::ErrorKind::BrokenPipe {
            Self::ClosedPipe(message)
        } else {
            Self::Failed(message)
        }
    }
}

fn hook(
    host: &dyn Host,
    raw_hook: Option<&str>,
    raw: &[u8],
    inproc: Option<HookHandler>,
) -> Result<i32, HookError> {
    let event = match native::parse(host, raw_hook, raw, !replay::active()) {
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
    if let Some(reply) = replay::observe(&event) {
        let output = host.render(&event, &reply);
        io::stdout()
            .write_all(output.stdout.as_bytes())
            .map_err(|err| err.to_string())?;
        eprint!("{}", output.stderr);
        return Ok(output.code);
    }
    if let Some(code) = wsl::forward(host, raw_hook, &event, raw)? {
        return Ok(code);
    }
    let cwd = std::env::current_dir().map_err(|err| err.to_string())?;
    let root = event.cwd.as_deref().unwrap_or(&cwd);
    if crate::hook_repository(root, &event).is_none() {
        return Ok(0);
    }
    aigit_plugin_kit::log::about(Some(root), None);
    if let Some(handler) = inproc
        && let Some(code) = handler(host, &event)?
    {
        return Ok(code);
    }
    let program = platform::invoked_exe().map_err(|e| e.to_string())?;
    let base = match std::env::var_os("AIGIT_AGENT_BIN") {
        Some(path) => PathBuf::from(path),
        None => program
            .parent()
            .and_then(|p| platform::find_in_dir(p, "aigit-agent"))
            .ok_or("请用 AIGIT_AGENT_BIN 指定配套的 aigit-agent 程序")?,
    };
    if !base.is_absolute() {
        return Err("AIGIT_AGENT_BIN 需要绝对路径".into());
    }
    let mut command = Command::new(base);
    if let Some(dir) = &event.cwd {
        command.current_dir(dir);
    }
    let mut child = command
        .args(["host", "hook", host.name()])
        .arg(platform::plugin_launcher().unwrap_or(program))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 aigit-agent 失败：{e}"))?;
    let result = client::exchange(
        host,
        host.name(),
        &event,
        &mut BufReader::new(child.stdout.take().unwrap()),
        &mut child.stdin.take().unwrap(),
        &mut io::stdout().lock(),
    );
    let status = child.wait().map_err(|e| e.to_string())?;
    let code = result?;
    if !status.success() {
        return Err(format!("aigit-agent 异常退出：{status}").into());
    }
    Ok(code)
}

fn deliver(host: &dyn Host, op: &str) -> Result<i32, String> {
    let request: WakeRequest = frame::read_line(&mut io::stdin().lock(), "读取会话消息请求")?;
    if request.version != CONTRACT_VERSION || request.id != host.name() {
        return Err("会话消息请求的宿主名或版本不匹配".into());
    }
    let call = WakeCall {
        session: &request.session,
        dir: &request.dir,
        address: request.address.as_deref(),
        text: &request.text,
    };
    let mut output = io::stdout().lock();
    match op {
        "steer" => {
            let reply = SteerResponse {
                version: CONTRACT_VERSION,
                id: request.id,
                result: host.steer(&call, request.turn.as_deref()),
            };
            frame::send(&mut output, &reply)?;
        }
        "queue" => frame::send(
            &mut output,
            &WakeResponse::new(host.name(), host.queue(&call)),
        )?,
        "wake" => frame::send(
            &mut output,
            &WakeResponse::new(host.name(), host.wake(&call)),
        )?,
        _ => unreachable!(),
    }
    Ok(0)
}

fn add_steer_capability(host: &dyn Host, reply: &mut Value) {
    if host.can_steer() {
        reply["session_steer"] = json!(true);
        reply["session_interrupt"] = json!(true);
    }
}

fn metadata(host: &dyn Host) -> Value {
    let mut matchers = json!(host.before_tool_spec());
    let text = host.render_matchers(&mut matchers);
    let mut metadata = json!({
        "version": CONTRACT_VERSION,
        "id": host.name(),
        "matchers": matchers,
        "text": text,
    });
    if host.can_launch() {
        metadata["session_launch"] = json!(true);
        metadata["unattended_launch"] = json!(host.can_launch_unattended());
        if host.can_select_launch_speed() {
            metadata["launch_speed"] = json!(true);
        }
    }
    if host.can_list_models() {
        metadata["model_list"] = json!(true);
    }
    if host.can_quota() {
        metadata["quota"] = json!(true);
    }
    if host.can_stop_reason() {
        metadata["stop_reason"] = json!(true);
    }
    if host.can_read_recent() {
        metadata["session_recent"] = json!(true);
        metadata["session_recent_batch"] = json!(true);
        metadata["session_recent_window"] = json!(true);
        if host.recent_logs().is_some() {
            metadata["session_recent_revision"] = json!(true);
        }
    }
    add_steer_capability(host, &mut metadata);
    metadata
}

fn launch(host: &dyn Host) -> Result<i32, String> {
    let frame: LaunchFrame = frame::read_line(&mut io::stdin().lock(), "读取会话启动请求")?;
    if frame.version != CONTRACT_VERSION || frame.id != host.name() {
        return Err("会话启动请求的宿主名或版本不匹配".into());
    }
    let plan = if frame.request.speed.is_some()
        && (!frame.request.unattended || !host.can_select_launch_speed())
    {
        Err(LaunchError::new(
            "speed_unsupported",
            "这个宿主不支持本次启动指定速度",
        ))
    } else {
        host.launch(&frame.request)
    };
    answer(host, "plan", plan.map(|plan| json!(plan)))
}

fn quota(host: &dyn Host) -> Result<i32, String> {
    let frame: QuotaFrame = frame::read_line(&mut io::stdin().lock(), "读取额度请求")?;
    if frame.version != CONTRACT_VERSION || frame.id != host.name() {
        return Err("额度请求的宿主名或版本不匹配".into());
    }
    if frame.model.as_ref().is_some_and(|m| m.trim().is_empty()) {
        return Err("模型名不能为空".into());
    }
    let result = host.quota(frame.model.as_deref());
    answer(host, "quota", result.map(|quota| json!(quota)))
}

fn stop_reason(host: &dyn Host) -> Result<i32, String> {
    let frame: StopReasonFrame = frame::read_line(&mut io::stdin().lock(), "读取停止原因请求")?;
    if frame.version != CONTRACT_VERSION || frame.id != host.name() {
        return Err("停止原因请求的宿主名或版本不匹配".into());
    }
    if frame.session.trim().is_empty() {
        return Err("会话号不能为空".into());
    }
    let result = host.stop_reason(&frame.session, &frame.selector);
    answer(host, "stop_reason", result.map(|stop| json!(stop)))
}

fn recent(host: &dyn Host, batch: bool) -> Result<i32, String> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut logs = host.recent_logs();
    loop {
        let request: RecentFrame = frame::read_line(&mut input, "读取会话记录请求")?;
        let mut reply = recent_reply(host, &request, logs.as_mut())?;
        if batch {
            reply["session"] = Value::String(request.session);
        }
        frame::send(&mut output, &reply)?;
        if !batch || input.fill_buf().map_err(|e| e.to_string())?.is_empty() {
            return Ok(0);
        }
    }
}

fn recent_reply(
    host: &dyn Host,
    frame: &RecentFrame,
    logs: Option<&mut LogLookup>,
) -> Result<Value, String> {
    if frame.version != CONTRACT_VERSION || frame.id != host.name() {
        return Err("会话记录请求的宿主名或版本不匹配".into());
    }
    if let Some(marker) = &frame.marker {
        if marker.trim().is_empty() || marker.contains(['\n', '\r']) {
            return Err("会话标记需要是一行非空文本".into());
        }
        let found = host.recent_marker(&frame.session, marker, frame.window.clone());
        return Ok(response(
            host,
            "marker_match",
            found.map(|found| json!(found)),
        ));
    }
    let Some(lookup) = logs else {
        let said = host.recent(&frame.session, frame.last);
        return Ok(response(host, "said", said.map(|said| json!(said))));
    };
    let (mut reply, revision) = match lookup(&frame.session).and_then(|log| log.activity(frame)) {
        Ok(Activity::Read { said, revision }) => {
            (response(host, "said", Ok(json!(said))), revision)
        }
        Ok(Activity::Unchanged(revision)) => {
            (response(host, "unchanged", Ok(json!(true))), Some(revision))
        }
        Err(error) => return Ok(response(host, "said", Err(error))),
    };
    if let Some(revision) = revision {
        reply["revision"] = Value::String(revision);
    }
    Ok(reply)
}

/// Success carries its value under `key`; a refusal carries a code and a message.
fn response(host: &dyn Host, key: &str, result: Result<Value, LaunchError>) -> Value {
    let mut reply = json!({"version": CONTRACT_VERSION, "id": host.name()});
    match result {
        Ok(value) => {
            reply["ok"] = json!(true);
            reply[key] = value;
        }
        Err(error) => {
            reply["ok"] = json!(false);
            reply["error"] = json!(error.code);
            reply["message"] = json!(error.message);
        }
    }
    reply
}

fn answer(host: &dyn Host, key: &str, result: Result<Value, LaunchError>) -> Result<i32, String> {
    frame::send(&mut io::stdout().lock(), &response(host, key, result))?;
    Ok(0)
}

/// Run a standalone native adapter using the common command-line protocol.
pub fn run(host: &dyn Host, setup: fn() -> Result<i32, String>) -> Result<i32, String> {
    run_with_hook(host, setup, None)
}

/// Run a standalone native adapter with an optional in-process hook fast-path.
pub fn run_with_hook(
    host: &dyn Host,
    setup: fn() -> Result<i32, String>,
    inproc: Option<HookHandler>,
) -> Result<i32, String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("metadata") if args.len() == 1 => {
            frame::send(&mut io::stdout().lock(), &metadata(host))?;
            Ok(0)
        }
        Some("current-session") if args.len() == 1 => {
            let response = json!({
                "version": CONTRACT_VERSION,
                "id": host.name(),
                "current_session": host.current_session(),
                "in_agent": host.in_agent(),
                "session_env": host.session_env(),
            });
            frame::send(&mut io::stdout().lock(), &response)?;
            Ok(0)
        }
        Some("sessions") if args.len() == 1 => {
            let mut sessions = host.sessions()?;
            add_steer_capability(host, &mut sessions);
            frame::send(&mut io::stdout().lock(), &sessions)?;
            Ok(0)
        }
        Some("setup") if args.len() == 1 => setup(),
        Some("launch") if args.len() == 1 => launch(host),
        Some("quota") if args.len() == 1 => quota(host),
        Some("stop-reason") if args.len() == 1 => stop_reason(host),
        Some(op @ ("recent" | "recent-batch")) if args.len() == 1 => {
            recent(host, op == "recent-batch")
        }
        Some("models") if args.len() == 1 => {
            answer(host, "list", host.models().map(|list| json!(list)))
        }
        Some("hook") if args.len() <= 2 => {
            let mut raw = Vec::new();
            io::stdin()
                .read_to_end(&mut raw)
                .map_err(|e| e.to_string())?;
            match hook(host, args.get(1).map(String::as_str), &raw, inproc) {
                Ok(code) => Ok(code),
                Err(HookError::Failed(message)) => Err(message),
                Err(HookError::ClosedPipe(message)) => {
                    eprintln!("{}: {message}", host.name());
                    aigit_plugin_kit::note!("broken_pipe", "{}: {message}", host.name());
                    Ok(1)
                }
            }
        }
        Some(op @ ("wake" | "queue" | "steer")) if args.len() == 1 => deliver(host, op),
        _ => Err(format!(
            "用法：aigit-agent-{} hook [事件] | setup | wake | queue | steer | metadata | current-session | sessions | launch | models | quota | stop-reason | recent | recent-batch",
            host.name()
        )),
    }
}
