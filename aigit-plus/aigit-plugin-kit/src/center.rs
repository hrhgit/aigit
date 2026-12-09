//! 问中心、等中心：`aigit request` 和几条读、等的命令，给插件一个现成的写法。
//!
//! 看很多改动用一次 `latest`，不一个一个 `show`；要最新的事件序号问 `main`，不借
//! `plugin ls`；等事件、等落地各起一个 aigit 在里面等，不自己轮询；要连着问很多句
//! 就开一个 `Stream`（`aigit request --stream`），整批只起一个 aigit。

use crate::{Error, Result};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// aigit 回答里的错误码，换成插件这边的（认不出的算 `aigit`）。
fn code(said: &Value) -> &'static str {
    match said["error"].as_str() {
        Some("not_a_repo") => "not_a_repo",
        Some("not_initialized") => "not_initialized",
        Some("usage") => "usage",
        Some("not_found") => "not_found",
        Some("protocol") => "protocol",
        Some("rejected") => "rejected",
        Some("canceled") => "canceled",
        Some("git") => "git",
        Some("plugin_not_found") => "plugin_not_found",
        Some("cancel_refused") => "cancel_refused",
        Some("cancel_pending") => "cancel_pending",
        Some("stale") => "stale",
        Some("closed") => "closed",
        Some("conflict") => "conflict",
        Some("landing_outside") => "landing_outside",
        Some("rewound") => "rewound",
        Some("main_moved") => "main_moved",
        Some("replaced") => "replaced",
        Some("not_fast_forward") => "not_fast_forward",
        Some("unrelated") => "unrelated",
        Some("timed_out") => "timed_out",
        _ => "aigit",
    }
}

/// 中心不照办时的回答：错误码、给人看的话和 `data`，原样给出，调用方按错误码分开处理
/// （`answer`）。
#[derive(Debug, Clone)]
pub struct Refused {
    pub code: String,
    pub message: String,
    pub data: Value,
}

/// 在 `cwd` 里发一个请求：照办了是 `Ok(Ok(回答))`；中心不照办（`ok: false`）是
/// `Ok(Err(Refused))`，错误码和 `data` 都在；连 aigit 都没跑成、回答不是 JSON 才是 `Err`。
/// 要按错误码分开处理的请求（`advance` 的 `rewound`、`conflict`，取消的
/// `cancel_pending`）用它，不用 `request`。
pub fn answer(cwd: &Path, req: &Value) -> Result<std::result::Result<Value, Refused>> {
    let input = req.to_string();
    let Some(out) = crate::aigit::run(cwd, &["request"], Some(input.as_bytes())) else {
        return crate::err("aigit", "没能运行 aigit request");
    };
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if said["ok"] == Value::Bool(false) && said["error"].is_string() {
        return Ok(Err(Refused {
            code: said["error"].as_str().unwrap_or("").to_string(),
            message: said["message"].as_str().unwrap_or("").to_string(),
            data: said["data"].clone(),
        }));
    }
    checked(said, "aigit request", &out.stderr).map(Ok)
}

/// 把别处用 git 做的提交并进主干（`{"op":"advance"}`，见 `docs/core/main-branch.md`）。
#[derive(Debug, Clone, Default)]
pub struct Advance<'a> {
    /// 要并进来的提交，要已经在这个仓库里。
    pub commit: &'a str,
    /// 调用方看到的主干：中心的主干已经不在它后面（被退回过）就不并，错误码 `rewound`。
    pub base: Option<&'a str>,
    /// 分开了做合并提交（第一个父提交是主干）；不写时分开了报 `not_fast_forward`。
    pub merge: bool,
    /// 跟着一个会落地的中心走：新来的提交可以带落地说明行。不写时带了报 `landing_outside`。
    pub landings: bool,
    /// 合并提交的说明。
    pub message: Option<&'a str>,
    /// 请求号：重发取回同一个回答。
    pub request_id: Option<&'a str>,
}

/// 发 `advance`。回答有 `main`、`from`、`advanced`、`merged`；不并时的错误码有
/// `rewound`、`not_fast_forward`、`conflict`（`data.paths`）、`landing_outside`
/// （`data.commits`）、`unrelated`、`main_moved`。
pub fn advance(cwd: &Path, ask: &Advance) -> Result<std::result::Result<Value, Refused>> {
    let mut req = json!({
        "op": "advance", "commit": ask.commit, "merge": ask.merge, "landings": ask.landings,
    });
    for (key, value) in [
        ("base", ask.base),
        ("message", ask.message),
        ("request_id", ask.request_id),
    ] {
        if let Some(value) = value {
            req[key] = json!(value);
        }
    }
    answer(cwd, &req)
}

/// 一个回答：`ok` 不是 false 的原样给出，是 false 的变成错误（带它的 `message`）。
fn checked(said: Value, what: &str, stderr: &[u8]) -> Result<Value> {
    if said.is_object() && said["ok"] != Value::Bool(false) {
        return Ok(said);
    }
    let message = said["message"]
        .as_str()
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let err = String::from_utf8_lossy(stderr).trim().to_string();
            if err.is_empty() {
                format!("{what} 没有给出回答")
            } else {
                err
            }
        });
    Err(Error::new(code(&said), message))
}

/// 在 `cwd` 里发一个请求（`aigit request`），给出回答。回答说 `ok: false` 时是错误。
pub fn request(cwd: &Path, req: &Value) -> Result<Value> {
    let input = req.to_string();
    let Some(out) = crate::aigit::run(cwd, &["request"], Some(input.as_bytes())) else {
        return crate::err("aigit", "没能运行 aigit request");
    };
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    checked(said, "aigit request", &out.stderr)
}

/// 所有开着的改动各自最新的一版，一次问完（`{"op":"latest","open":true}`）。每项有
/// `change`（带 `opened_seq`）、`version`、`dir`、`latest_landed`、`first_base`；
/// `conflicts` 为真时还有 `conflicts`。顶层 `main` 是读的那一刻的主干。
pub fn latest_open(cwd: &Path, conflicts: bool) -> Result<Value> {
    request(
        cwd,
        &json!({"op": "latest", "open": true, "conflicts": conflicts}),
    )
}

/// 一批改动各自最新的一版，按问的次序一个号一项（`{"op":"latest","ids":[…]}`）。
pub fn latest(cwd: &Path, ids: &[&str], conflicts: bool) -> Result<Value> {
    request(
        cwd,
        &json!({"op": "latest", "ids": ids, "conflicts": conflicts}),
    )
}

/// 最新的事件序号（`{"op":"main"}` 的 `last_event`，交出来之前已落盘）：从它往后读就
/// 不会漏掉以后的事件。
pub fn last_event(cwd: &Path) -> Result<i64> {
    let said = request(cwd, &json!({"op": "main"}))?;
    said["last_event"].as_i64().ok_or_else(|| {
        Error::new(
            "aigit",
            "aigit 的回答里没有 last_event：它太旧了，升级 aigit",
        )
    })
}

/// 读 `since` 之后的事件，只要 `kinds` 这几种（空的是都要），没有时最多等 `wait` 秒
/// （`aigit events --since … --kind … --wait … --json`）。给出 `{"events":[…],"next":N}`，
/// 下次从 `next` 读。
pub fn events(cwd: &Path, since: i64, kinds: &[&str], wait: u64) -> Result<Value> {
    let (since, wait) = (since.to_string(), wait.to_string());
    let mut args = vec!["events", "--json", "--since", &since, "--wait", &wait];
    for kind in kinds {
        args.extend(["--kind", kind]);
    }
    let Some(out) = crate::aigit::run(cwd, &args, None) else {
        return crate::err("aigit", "没能运行 aigit events");
    };
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    checked(said, "aigit events", &out.stderr)
}

/// 等一个排队的请求离开队列（`aigit queue wait <号> --json`），最多 `timeout` 秒；
/// `settled` 时 hook 说还要等也接着等。给出退出码和回答：0 落了或内容已在主干里，
/// 1 被退回或取消（回答是错误的样子，请求在 `data.entry`），2 hook 说还要等，3 到时
/// 还在排（`timed_out`）。没能运行 aigit、回答读不出时是错误。
pub fn queue_wait(cwd: &Path, entry: i64, timeout: u64, settled: bool) -> Result<(i32, Value)> {
    let (entry, timeout) = (entry.to_string(), timeout.to_string());
    let mut args = vec!["queue", "wait", &entry, "--timeout", &timeout, "--json"];
    if settled {
        args.push("--settled");
    }
    let Some(out) = crate::aigit::run(cwd, &args, None) else {
        return crate::err("aigit", "没能运行 aigit queue wait");
    };
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    if !said.is_object() {
        return checked(said, "aigit queue wait", &out.stderr).map(|v| (1, v));
    }
    Ok((out.status.code().unwrap_or(1), said))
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
    /// 丢掉时先关上它。
    input: Option<ChildStdin>,
    /// 丢掉时在 `wait()` 前关上它，防止子进程写满 stdout 管道后死锁。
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

    /// 读取子进程最近写到 stderr 的诊断文本（断流时短暂等 drainer 排完，最长 50ms）。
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
        if said["ok"] == Value::Bool(false) && said["error"].is_string() {
            return Ok(Err(Refused {
                code: said["error"].as_str().unwrap_or("").to_string(),
                message: said["message"].as_str().unwrap_or("").to_string(),
                data: said["data"].clone(),
            }));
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

#[cfg(test)]
mod tests {
    use super::{Stream, StreamBreak, checked};
    use serde_json::json;
    use std::ffi::OsStr;
    use std::process::Command;

    #[test]
    fn an_answer_that_says_ok_false_is_an_error() {
        let ok = checked(json!({"ok": true, "main": "m"}), "x", b"").unwrap();
        assert_eq!(ok["main"], "m");
        // An answer without `ok` (a read) is an answer too.
        assert!(checked(json!({"events": []}), "x", b"").is_ok());
        let e = checked(
            json!({"ok": false, "error": "not_found", "message": "没有排队记录 9"}),
            "x",
            b"",
        )
        .unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            ("not_found", "没有排队记录 9")
        );
        for known in [
            "stale",
            "closed",
            "conflict",
            "landing_outside",
            "rewound",
            "main_moved",
            "replaced",
        ] {
            let e = checked(
                json!({"ok": false, "error": known, "message": "why"}),
                "x",
                b"",
            )
            .unwrap_err();
            assert_eq!(e.code, known);
        }
        let e = checked(json!({"ok": false, "error": "new_kind"}), "x", b"").unwrap_err();
        assert_eq!(e.code, "aigit");
        // Nothing readable: what it said on stderr, or that it said nothing.
        let e = checked(serde_json::Value::Null, "aigit x", b"boom\n").unwrap_err();
        assert_eq!(e.message, "boom");
        let e = checked(serde_json::Value::Null, "aigit x", b"").unwrap_err();
        assert_eq!(e.message, "aigit x 没有给出回答");
    }

    #[test]
    fn stream_raw_ask_preserves_refusals_and_distinguishes_before_and_after_send() {
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *'"stale"'*) printf '{"ok":false,"error":"stale","message":"stale","data":{"latest":"v2"}}\n' ;;
    *'"custom_err"'*) printf '{"ok":false,"error":"custom_code","message":"custom","data":{"k":1}}\n' ;;
    *'"echo_env"'*) printf '{"ok":true,"custom":"%s","hook":"%s"}\n' "$AIGIT_KIT_CUSTOM_ENV" "$AIGIT_HOOK" ;;
    *'"die_silent"'*) exit 0 ;;
    *) printf '{"ok":true,"got":"ping"}\n' ;;
  esac
done
"#;
        let mut cmd = Command::new(crate::platform::shell_program());
        cmd.args(["-c", script])
            .env("AIGIT_KIT_CUSTOM_ENV", "hello");
        let mut stream = Stream::open_command(cmd).unwrap();
        assert!(stream.pid() > 0);

        // raw_ask preserves ok: false, exact error code, and data without breaking the stream.
        let stale = stream.raw_ask(&json!({"op": "stale"})).unwrap();
        assert_eq!(stale["ok"], false);
        assert_eq!(stale["error"], "stale");
        assert_eq!(stale["data"]["latest"], "v2");

        // answer returns Ok(Err(Refused)) with exact custom error code and data.
        let refused = stream
            .answer(&json!({"op": "custom_err"}))
            .unwrap()
            .unwrap_err();
        assert_eq!(refused.code, "custom_code");
        assert_eq!(refused.data["k"], 1);

        // ask folds known error code ("stale") accurately.
        let err = stream.ask(&json!({"op": "stale"})).unwrap_err();
        assert_eq!(err.code, "stale");

        // Still alive after business errors.
        let ok = stream.ask(&json!({"op": "ping"})).unwrap();
        assert_eq!(ok["got"], "ping");

        // Child exits without replying -> AfterSend.
        let after = stream.raw_ask(&json!({"op": "die_silent"})).unwrap_err();
        assert!(matches!(after, StreamBreak::AfterSend(_)), "{after:?}");

        // Wait briefly for child exit to be observed -> subsequent call returns BeforeSend.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if matches!(
                stream.raw_ask(&json!({"op": "ping"})),
                Err(StreamBreak::BeforeSend(_))
            ) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(matches!(
            stream.raw_ask(&json!({"op": "ping"})),
            Err(StreamBreak::BeforeSend(_))
        ));

        // open_with passes custom exe and envs while clearing inherited hook env.
        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!(
                "aigit-kit-stream-open-with-{}-{}",
                std::process::id(),
                crate::now()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let fake = dir.join("fake-aigit");
            std::fs::write(&fake, format!("#!/bin/sh\n{script}")).unwrap();
            crate::platform::set_executable(&fake).unwrap();
            // 并发测试线程若恰好在 write 期间 fork→exec，内核可能短暂报 ETXTBSY（Text file busy）。
            let mut s = loop {
                match Stream::open_with(
                    &dir,
                    Some(fake.as_os_str()),
                    &[("AIGIT_KIT_CUSTOM_ENV", OsStr::new("from-open-with"))],
                ) {
                    Ok(s) => break s,
                    Err(e) if e.message.contains("Text file busy") => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(e) => panic!("open_with failed: {e:?}"),
                }
            };
            let got = s.raw_ask(&json!({"op": "echo_env"})).unwrap();
            assert_eq!(got["custom"], "from-open-with");
            assert_eq!(got["hook"], "");
            drop(s);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// 回归 S2 + L2：子进程先吐非 JSON 再写满 256 KiB stdout 管道时，Drop 关闭 stdout 并限时强杀，
    /// 绝不死锁；子进程崩溃时保留 stderr 诊断信息。
    #[test]
    fn stream_drop_does_not_deadlock_on_stdout_flood_and_captures_stderr() {
        let flood = r#"
IFS= read -r _line
printf 'NOT_JSON\n'
dd if=/dev/zero bs=4096 count=64 2>/dev/null | tr '\0' 'A'
sleep 30
"#;
        let mut cmd = Command::new(crate::platform::shell_program());
        cmd.args(["-c", flood]);
        let mut s = Stream::open_command(cmd).unwrap();
        let err = s.raw_ask(&json!({"op": "main"})).unwrap_err();
        assert!(matches!(err, StreamBreak::AfterSend(_)), "{err:?}");
        let t0 = std::time::Instant::now();
        drop(s);
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(3),
            "Stream::drop 不得在 stdout 管道写满时死锁：{:?}",
            t0.elapsed()
        );

        let crash = r#"
IFS= read -r _line
echo 'FATAL: simulated sqlite io error' >&2
exit 1
"#;
        let mut cmd2 = Command::new(crate::platform::shell_program());
        cmd2.args(["-c", crash]);
        let mut s2 = Stream::open_command(cmd2).unwrap();
        let err2 = s2.raw_ask(&json!({"op": "main"})).unwrap_err();
        let msg = err2.into_message();
        assert!(
            msg.contains("FATAL: simulated sqlite io error"),
            "断流报错应保留子进程 stderr：{msg}"
        );
    }
}
