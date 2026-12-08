//! 问中心、等中心：`aigit request` 和几条读、等的命令，给插件一个现成的写法。
//!
//! 看很多改动用一次 `latest`，不一个一个 `show`；要最新的事件序号问 `main`，不借
//! `plugin ls`；等事件、等落地各起一个 aigit 在里面等，不自己轮询；要连着问很多句
//! 就开一个 `Stream`（`aigit request --stream`），整批只起一个 aigit。

use crate::{Error, Result};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

/// aigit 回答里的错误码，换成插件这边的（认不出的算 `aigit`）。
fn code(said: &Value) -> &'static str {
    match said["error"].as_str() {
        Some("not_a_repo") => "not_a_repo",
        Some("usage") => "usage",
        Some("not_found") => "not_found",
        Some("protocol") => "protocol",
        Some("rejected") => "rejected",
        Some("canceled") => "canceled",
        Some("git") => "git",
        Some("plugin_not_found") => "plugin_not_found",
        Some("cancel_refused") => "cancel_refused",
        Some("cancel_pending") => "cancel_pending",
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

/// 一个开着的 `aigit request --stream`：一句请求一行写进去，一行回答读回来，整批只起
/// 一个 aigit。丢掉它就关上输入，aigit 读到头自己退出。
pub struct Stream {
    child: Child,
    /// 丢掉时先关上它。
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Stream {
    /// 在 `cwd` 里开一个。
    pub fn open(cwd: &Path) -> Result<Self> {
        let mut cmd = crate::aigit::command(cwd);
        cmd.args(["request", "--stream"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::new("aigit", format!("没能运行 aigit request --stream：{e}")))?;
        let input = child.stdin.take().expect("piped stdin");
        let output = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            input: Some(input),
            output,
        })
    }

    /// 问一句，等它的回答。回答说 `ok: false` 时是错误；流断了也是错误，之后别再用它。
    pub fn ask(&mut self, req: &Value) -> Result<Value> {
        let Some(input) = self.input.as_mut() else {
            return crate::err("aigit", "aigit request --stream 已经关了");
        };
        writeln!(input, "{req}")?;
        input.flush()?;
        let mut line = String::new();
        if self.output.read_line(&mut line)? == 0 {
            return crate::err("aigit", "aigit request --stream 提前结束了");
        }
        let said: Value = serde_json::from_str(&line)?;
        checked(said, "aigit request --stream", &[])
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // 关上输入它就退出；等它，免得留下僵尸进程。
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::checked;
    use serde_json::json;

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
        let e = checked(json!({"ok": false, "error": "new_kind"}), "x", b"").unwrap_err();
        assert_eq!(e.code, "aigit");
        // Nothing readable: what it said on stderr, or that it said nothing.
        let e = checked(serde_json::Value::Null, "aigit x", b"boom\n").unwrap_err();
        assert_eq!(e.message, "boom");
        let e = checked(serde_json::Value::Null, "aigit x", b"").unwrap_err();
        assert_eq!(e.message, "aigit x 没有给出回答");
    }
}
