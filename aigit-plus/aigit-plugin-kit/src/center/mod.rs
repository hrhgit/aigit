//! 问中心、等中心：`aigit request`、`Client` 和几条读、等的命令，给插件一个现成的写法。
//!
//! 看很多改动用一次 `latest`（每 200 个分批），不一个一个 `show`；要最新的事件序号问
//! `main`，不借 `plugin ls`；等事件、等落地各起一个 aigit 在里面等，不自己轮询；要连着
//! 问很多句就开一个 [`Stream`]（`aigit request --stream`），整批只起一个 aigit。

mod stream;

pub use stream::{Stream, StreamBreak};

use crate::{Error, Result};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Output;

/// `latest` 每次请求最多带的改动号数量。
pub const LATEST_BATCH_SIZE: usize = 200;

/// 中心 / CLI JSON 回答是否表示成功：唯一判法是 `ok == true`。
///
/// 兼容过渡：内核极少数 JSON 输出（如 `aigit --version --json`）尚未带 `ok` 字段，
/// 这里在一处把“JSON 对象、缺 `ok` 且未带 `error`”暂按成功放行。
/// 删除条件：内核补齐全部 `--json` 输出的 `ok: true`，且不再兼容缺 `ok` 字段的旧版
/// `aigit` 后，删除 `None` 分支，只认 `Some(Value::Bool(true))`。
pub fn is_ok_response(said: &Value) -> bool {
    match said.get("ok") {
        Some(Value::Bool(ok)) => *ok,
        None => said.is_object() && said.get("error").is_none(),
        Some(_) => false,
    }
}

/// aigit 回答里的错误码，换成插件这边的（认不出的算 `aigit`）。
fn code_str(raw: Option<&str>) -> &'static str {
    match raw {
        Some("not_a_repo") => "not_a_repo",
        Some("not_initialized") => "not_initialized",
        Some("not_aigit") => "not_aigit",
        Some("usage") => "usage",
        Some("not_found") => "not_found",
        Some("protocol") => "protocol",
        Some("rejected") => "rejected",
        Some("canceled") => "canceled",
        Some("git") => "git",
        Some("plugin_not_found") => "plugin_not_found",
        Some("cancel_refused") => "cancel_refused",
        Some("cancel_pending") => "cancel_pending",
        Some("cannot_cancel") => "cannot_cancel",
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
        Some("no_main") => "no_main",
        Some("not_on_main") => "not_on_main",
        Some("reverted") => "reverted",
        Some("held") => "held",
        Some("changed") => "changed",
        Some("path") => "path",
        Some("no_paths") => "no_paths",
        Some("submodule") => "submodule",
        Some("io") => "io",
        Some("db") => "db",
        Some("json") => "json",
        Some("digest") => "digest",
        Some("bad_ref") => "bad_ref",
        Some("nested") => "nested",
        Some("format") => "format",
        Some("exists") => "exists",
        Some("no_branch") => "no_branch",
        Some("name") => "name",
        Some("invalid") => "invalid",
        Some("ambiguous") => "ambiguous",
        Some("state") => "state",
        Some("busy") => "busy",
        Some("config") => "config",
        Some("lock") => "lock",
        Some("command_failed") => "command_failed",
        _ => "aigit",
    }
}

fn code(said: &Value) -> &'static str {
    code_str(said["error"].as_str())
}

/// 中心不照办时的回答：错误码、给人看的话和 `data`，原样给出，调用方按错误码分开处理
/// （`answer`）。
#[derive(Debug, Clone)]
pub struct Refused {
    pub code: String,
    pub message: String,
    pub data: Value,
}

impl Refused {
    pub(super) fn from_value(said: &Value) -> Option<Self> {
        if said["ok"] == Value::Bool(false) && said["error"].is_string() {
            return Some(Self {
                code: said["error"].as_str().unwrap_or("").to_string(),
                message: said["message"].as_str().unwrap_or("").to_string(),
                data: said["data"].clone(),
            });
        }
        None
    }

    fn into_error(self) -> Error {
        Error::new(code_str(Some(&self.code)), self.message)
    }
}

/// 检查回答：`ok == true`（及 `is_ok_response` 的单点兼容分支）原样给出，否则变成结构化错误。
pub fn checked(said: Value, what: &str, stderr: &[u8]) -> Result<Value> {
    if is_ok_response(&said) {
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

fn checked_exit(exit_ok: bool, said: Value, what: &str, stderr: &[u8]) -> Result<Value> {
    if !exit_ok && said.get("ok") != Some(&Value::Bool(true)) {
        let mut failed = said;
        if failed.is_object() && failed.get("ok").is_none() {
            failed["ok"] = Value::Bool(false);
        }
        return checked(failed, what, stderr);
    }
    checked(said, what, stderr)
}

fn run_raw(
    cwd: &Path,
    agent: Option<&str>,
    args: &[&str],
    paths: &[PathBuf],
    input: Option<&[u8]>,
    what: &str,
) -> Result<(Output, Value)> {
    let mut cmd = crate::aigit::command(cwd);
    cmd.args(args);
    if let Some(agent) = agent {
        cmd.env("AIGIT_AGENT", agent);
    }
    for path in paths {
        cmd.arg("--path").arg(path);
    }
    let Some(out) = crate::aigit::output(&mut cmd, input) else {
        return crate::err("aigit", format!("没能运行 {what}"));
    };
    let said: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    Ok((out, said))
}

fn answer_with(
    cwd: &Path,
    agent: Option<&str>,
    req: &Value,
) -> Result<std::result::Result<Value, Refused>> {
    let input = req.to_string();
    let (out, said) = run_raw(
        cwd,
        agent,
        &["request"],
        &[],
        Some(input.as_bytes()),
        "aigit request",
    )?;
    if let Some(refused) = Refused::from_value(&said) {
        return Ok(Err(refused));
    }
    checked_exit(out.status.success(), said, "aigit request", &out.stderr).map(Ok)
}

fn command_json_answer(
    cwd: &Path,
    agent: Option<&str>,
    args: &[&str],
    paths: &[PathBuf],
) -> Result<std::result::Result<Value, Refused>> {
    let mut full = Vec::with_capacity(args.len() + 1);
    full.extend_from_slice(args);
    if !full.contains(&"--json") {
        full.push("--json");
    }
    let what = format!("aigit {}", args.join(" "));
    let (out, said) = run_raw(cwd, agent, &full, paths, None, &what)?;
    if let Some(refused) = Refused::from_value(&said) {
        return Ok(Err(refused));
    }
    checked_exit(out.status.success(), said, &what, &out.stderr).map(Ok)
}

/// 在 `cwd` 里运行 `aigit <args…> --json` 并按统一判法检查 `ok == true`。
pub fn command_json(cwd: &Path, args: &[&str]) -> Result<Value> {
    match command_json_answer(cwd, None, args, &[])? {
        Ok(val) => Ok(val),
        Err(refused) => Err(refused.into_error()),
    }
}

/// 在 `cwd` 里发一个请求：照办了是 `Ok(Ok(回答))`；中心不照办（`ok: false`）是
/// `Ok(Err(Refused))`，错误码和 `data` 都在；连 aigit 都没跑成、回答不是 JSON 才是 `Err`。
/// 要按错误码分开处理的请求（`advance` 的 `rewound`、`conflict`，取消的
/// `cancel_pending`）用它，不用 `request`。
pub fn answer(cwd: &Path, req: &Value) -> Result<std::result::Result<Value, Refused>> {
    answer_with(cwd, None, req)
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

/// 在 `cwd` 里发一个请求（`aigit request`），给出回答。回答说 `ok: false` 时是错误。
pub fn request(cwd: &Path, req: &Value) -> Result<Value> {
    match answer_with(cwd, None, req)? {
        Ok(val) => Ok(val),
        Err(refused) => Err(refused.into_error()),
    }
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

/// 兼容过渡：旧版 `aigit` 不认识 `op: "latest"` 时返回 `usage` 错误，这里在一处退回逐条
/// `aigit show <id> --json` 拼装成与 `latest` 相同的 `changes` 项结构。非单条查不到的
/// 中心级错误（如 `not_a_repo`、`db`、进程启动失败）直接向上报，不静默吞掉。
/// 删除条件：确认所有已部署的 `aigit` 内核都支持 `op: "latest"` 后整段删除。
fn latest_compat_show(
    cwd: &Path,
    agent: Option<&str>,
    ids: &[&str],
    conflicts: bool,
    main: &mut Option<Value>,
) -> Result<Vec<Value>> {
    let mut items = Vec::with_capacity(ids.len());
    for &id in ids {
        match command_json_answer(cwd, agent, &["show", id], &[])? {
            Ok(shown) => {
                if main.is_none() && !shown["main"].is_null() {
                    *main = Some(shown["main"].clone());
                }
                let mut item = json!({
                    "id": id,
                    "ok": true,
                    "change": shown["change"],
                    "version": shown["version"],
                    "dir": shown["dir"],
                });
                if conflicts && !shown["conflicts"].is_null() {
                    item["conflicts"] = shown["conflicts"].clone();
                }
                items.push(item);
            }
            Err(refused)
                if matches!(refused.code.as_str(), "not_found" | "ambiguous" | "usage") =>
            {
                items.push(json!({
                    "id": id,
                    "ok": false,
                    "error": refused.code,
                    "message": refused.message,
                }));
            }
            Err(refused) => return Err(refused.into_error()),
        }
    }
    Ok(items)
}

fn latest_with(cwd: &Path, agent: Option<&str>, ids: &[&str], conflicts: bool) -> Result<Value> {
    if ids.is_empty() {
        return Ok(json!({"ok": true, "changes": [], "main": Value::Null}));
    }
    let mut all_changes = Vec::with_capacity(ids.len());
    let mut main: Option<Value> = None;
    for chunk in ids.chunks(LATEST_BATCH_SIZE) {
        let req = json!({"op": "latest", "ids": chunk, "conflicts": conflicts});
        match answer_with(cwd, agent, &req)? {
            Ok(mut val) => {
                if main.is_none() && !val["main"].is_null() {
                    main = Some(val["main"].take());
                }
                if let Some(arr) = val["changes"].as_array_mut() {
                    all_changes.append(arr);
                }
            }
            Err(refused) if refused.code == "usage" => {
                let mut fallback = latest_compat_show(cwd, agent, chunk, conflicts, &mut main)?;
                all_changes.append(&mut fallback);
            }
            Err(refused) => return Err(refused.into_error()),
        }
    }
    Ok(json!({
        "ok": true,
        "changes": all_changes,
        "main": main.unwrap_or(Value::Null),
    }))
}

/// 一批改动各自最新的一版，按问的次序一个号一项（`{"op":"latest","ids":[…]}`），
/// 超过 200 个时自动分批；旧内核不认 `latest` 时在一处兼容退回 `show`，其余错误往上报。
pub fn latest(cwd: &Path, ids: &[&str], conflicts: bool) -> Result<Value> {
    latest_with(cwd, None, ids, conflicts)
}

/// 绑定到一个工作目录的 aigit 客户端（可选带 `AIGIT_AGENT`），与中心说话的唯一入口。
#[derive(Clone, Debug)]
pub struct Client {
    dir: PathBuf,
    agent: Option<String>,
}

impl Client {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
            agent: None,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn set_agent(&mut self, agent: Option<String>) {
        self.agent = agent;
    }

    pub fn json(&self, args: &[&str]) -> Result<Value> {
        match command_json_answer(&self.dir, self.agent.as_deref(), args, &[])? {
            Ok(val) => Ok(val),
            Err(refused) => Err(refused.into_error()),
        }
    }

    pub fn answer(&self, req: &Value) -> Result<std::result::Result<Value, Refused>> {
        answer_with(&self.dir, self.agent.as_deref(), req)
    }

    pub fn request(&self, req: &Value) -> Result<Value> {
        match self.answer(req)? {
            Ok(val) => Ok(val),
            Err(refused) => Err(refused.into_error()),
        }
    }

    pub fn latest(&self, ids: &[&str], conflicts: bool) -> Result<Value> {
        latest_with(&self.dir, self.agent.as_deref(), ids, conflicts)
    }

    pub fn publish(&self, paths: &[PathBuf]) -> Result<Value> {
        match command_json_answer(&self.dir, self.agent.as_deref(), &["publish"], paths)? {
            Ok(val) => Ok(val),
            Err(refused) => Err(refused.into_error()),
        }
    }

    pub fn status(&self) -> Result<Value> {
        self.json(&["status", "--no-plugins"])
    }

    pub fn queue_wait(&self, entry: i64, timeout: u64, settled: bool) -> Result<(i32, Value)> {
        queue_wait(&self.dir, entry, timeout, settled)
    }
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
    command_json(cwd, &args)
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
