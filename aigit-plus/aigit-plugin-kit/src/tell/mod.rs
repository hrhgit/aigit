//! 统一的送话接口：按改动或工作目录经 `aigit agent tell` / `aigit upstream at` 向 agent 交话、
//! 确认前提、标记重查或撤回，并查询远端信箱回执（`aigit upstream mail show`）。
//!
//! 路径统一经 `--paths-from -` 从标准输入传递（避免命令行过长或路径含特殊字符）；
//! 本机调用自带 `--json`，未装 `aigit-agent` 时由内核返回 `plugin_not_found` 直接归类为
//! [`TellOutcome::NoAgent`]，不再手扫 `PATH`。

mod mail_state;
#[cfg(test)]
mod tests;

pub use mail_state::{MAIL_KEEP_SECS, MailState};

use crate::aigit::{self, Side, parse_change_side};
use serde_json::{Value, json};
use std::path::Path;

/// 送话的目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellTarget<'a> {
    /// 按改动号自动定位：先查 `aigit show <改动> --json`，本机走 `aigit -C <目录> agent tell`，
    /// 远端在 `allow_remote` 为真时走 `aigit upstream at <改动>`。
    Change(&'a str),
    /// 调用方已知本机工作目录，直接走 `aigit -C <目录> agent tell`。
    LocalDir(&'a str),
    /// 调用方已知改动在远端机器，在 `allow_remote` 为真时直接走 `aigit upstream at <改动>`。
    RemoteChange(&'a str),
}

/// 要对这个键做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellAction<'a> {
    /// 交一句话（`--text`），可选 `--todo`、挂接路径（自动走 `--paths-from -`）与前提（`--version`/`--main`）。
    Say {
        text: &'a str,
        todo: bool,
        paths: &'a [String],
        version: Option<&'a str>,
        main: Option<&'a str>,
    },
    /// 仅确认先前的话在新的前提（`--version` / `--main`）下仍成立，不重发文字。
    Confirm {
        version: Option<&'a str>,
        main: Option<&'a str>,
    },
    /// 标记先前的话正在重新核对（`--checking`）。
    Checking,
    /// 撤回先前的话（`--clear`）。
    Clear,
}

/// 一次送话请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TellReq<'a> {
    pub target: TellTarget<'a>,
    pub key: &'a str,
    pub action: TellAction<'a>,
    /// 改动在别的机器上时是否经 `aigit upstream at` 走信箱投递；`false` 时直接返回 [`TellOutcome::DirRemote`]。
    pub allow_remote: bool,
}

/// 送话结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TellOutcome {
    /// 本机已送达（含 `aigit upstream at` 在本机直接跑完 `ran: true`）。
    /// `confirmed` 为 `true` 表示回答里有 `"confirmed": true`（前提确认命中原话）。
    Delivered { confirmed: bool },
    /// 远端目录已放进 `aigit-upstream` 信箱（`ran: false`），附信件号、信箱标识与目标位置。
    Queued {
        mail_id: i64,
        mail_box: Option<String>,
        machine: String,
        dir: String,
    },
    /// 本机未安装 `aigit-agent`（内核返回 `plugin_not_found`）。
    NoAgent,
    /// 非 `--todo` 附注没有附带任何路径（提前拒绝或 `aigit-agent` 报 `no_paths`）。
    NoPaths,
    /// 目标工作目录已删除（`dir_gone`）。
    DirGone,
    /// 目标在远端机器，但未启用远端投递、未装 `aigit-upstream` 或经信箱投递失败。
    DirRemote,
    /// 改动未记录工作目录或查不到（`dir_unknown`）。
    DirUnknown,
    /// 其他失败，保留结构化错误码和说明文字。
    Failed { code: String, message: String },
}

impl TellOutcome {
    /// 是否已送达本机或已成功放进远端信箱。
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Delivered { .. } | Self::Queued { .. })
    }

    /// 放进远端信箱时的信件号；本机送达或失败时是 `None`。
    pub fn mail_id(&self) -> Option<i64> {
        match self {
            Self::Queued { mail_id, .. } => Some(*mail_id),
            _ => None,
        }
    }

    /// 放进远端信箱时的 `(mail_id, mail_box)`；本机送达或失败时是 `None`。
    pub fn mail_ref(&self) -> Option<(i64, Option<&str>)> {
        match self {
            Self::Queued {
                mail_id, mail_box, ..
            } => Some((*mail_id, mail_box.as_deref())),
            _ => None,
        }
    }

    /// 本机前提确认是否命中了原话。
    pub fn confirmed(&self) -> bool {
        matches!(self, Self::Delivered { confirmed: true })
    }

    /// 映射到 `docs/plugins/conventions.md` 统一的 `held[].reason` 字段；成功时是 `None`。
    pub fn held_reason(&self) -> Option<&'static str> {
        match self {
            Self::Delivered { .. } | Self::Queued { .. } => None,
            Self::NoAgent => Some("no_agent"),
            Self::NoPaths => Some("no_paths"),
            Self::DirGone => Some("dir_gone"),
            Self::DirRemote => Some("dir_remote"),
            Self::DirUnknown => Some("dir_unknown"),
            Self::Failed { .. } => Some("tell_failed"),
        }
    }
}

/// 送话的完整回报：统一归类后的结果、命令的原始 JSON 回答（如有）、以及执行的命令行（供界面展示）。
#[derive(Debug, Clone)]
pub struct TellReport {
    pub outcome: TellOutcome,
    pub answer: Value,
    pub command: Option<String>,
}

/// 供 [`send_tell_with`] 使用的自定义 `aigit` 执行结果（如带超时或自定义 `PATH`）。
#[derive(Debug, Clone)]
pub struct TellExec {
    pub ok: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

/// 按默认方式（[`aigit::run`]）送话。
pub fn send_tell(cwd: &Path, req: &TellReq<'_>) -> TellReport {
    send_tell_with(cwd, req, |dir, args, input| {
        let out = aigit::run(dir, args, input).ok_or_else(|| "没能运行 aigit".to_string())?;
        Ok(TellExec {
            ok: out.status.success(),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    })
}

/// 用自定义执行器送话（供需要超时控制或自定义 `PATH` 的插件如 `aigit-web` 使用）。
pub fn send_tell_with<F>(cwd: &Path, req: &TellReq<'_>, mut run: F) -> TellReport
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    let (tell_args, stdin_text) = match build_tell_args(req.key, req.action) {
        Ok(built) => built,
        Err(report) => return *report,
    };
    let resolved = match resolve_target(cwd, req.target, req.allow_remote, &mut run) {
        Ok(target) => target,
        Err(report) => return *report,
    };
    let confirm_only = matches!(req.action, TellAction::Confirm { .. });
    let input = stdin_text.as_deref().map(str::as_bytes);
    match resolved {
        ResolvedTarget::Local(dir) => run_local(cwd, &dir, &tell_args, input, &mut run),
        ResolvedTarget::Remote { change, resolved } => run_remote(
            cwd,
            &change,
            resolved.as_ref().map(|(m, d)| (m.as_str(), d.as_str())),
            &tell_args,
            stdin_text.as_deref(),
            confirm_only,
            &mut run,
        ),
    }
}

/// 校验远端信箱回执归属的期望字段（防服务器重建 `mail.db` 后新信复用旧号导致误判，S19）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MailExpect<'a> {
    pub mail_box: Option<&'a str>,
    pub change: Option<&'a str>,
    pub dir: Option<&'a str>,
}

/// 查远端信箱单封信的精确状态（`aigit upstream mail show <id> --json`），
/// 查不到、身份不符、不认识的状态或未确认的前提确认返回 `None`。
pub fn upstream_mail_state(cwd: &Path, mail_id: i64) -> Option<MailState> {
    upstream_mail_state_checked(cwd, mail_id, MailExpect::default())
}

/// 同 [`upstream_mail_state`]，并核对 `mail_box`/`change`/`dir` 归属（S19），
/// 且对带 `meta.confirm_only == true` 的信件校验 `result` 中的 `confirmed: true`（S18）。
pub fn upstream_mail_state_checked(
    cwd: &Path,
    mail_id: i64,
    expect: MailExpect<'_>,
) -> Option<MailState> {
    let id_text = mail_id.to_string();
    let Some((true, said)) = aigit::json(cwd, &["upstream", "mail", "show", &id_text, "--json"])
    else {
        return None;
    };
    parse_mail_state_checked(&said, expect)
}

#[cfg(test)]
pub(crate) fn parse_mail_state(said: &Value) -> Option<MailState> {
    parse_mail_state_checked(said, MailExpect::default())
}

pub(crate) fn parse_mail_state_checked(said: &Value, expect: MailExpect<'_>) -> Option<MailState> {
    if !crate::center::is_ok_response(said) {
        return None;
    }
    if let Some(want_box) = expect.mail_box
        && said["mail_box"].as_str() != Some(want_box)
    {
        return None;
    }
    if let Some(want_change) = expect.change
        && let Some(got_change) = said["change"].as_str()
        && got_change != want_change
    {
        return None;
    }
    if let Some(want_dir) = expect.dir
        && let Some(got_dir) = said["dir"].as_str()
        && got_dir != want_dir
    {
        return None;
    }
    let state = said["state"].as_str().and_then(MailState::parse)?;
    if state == MailState::Done && said["meta"]["confirm_only"] == Value::Bool(true) {
        let res = said["result"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
            .unwrap_or(Value::Null);
        if !crate::center::is_ok_response(&res) || res["confirmed"] != Value::Bool(true) {
            return None;
        }
    }
    Some(state)
}

enum ResolvedTarget {
    Local(String),
    Remote {
        change: String,
        resolved: Option<(String, String)>,
    },
}

fn build_tell_args<'a>(
    key: &'a str,
    action: TellAction<'a>,
) -> Result<(Vec<&'a str>, Option<String>), Box<TellReport>> {
    let mut args = vec!["--key", key];
    let mut stdin_text = None;
    match action {
        TellAction::Say {
            text,
            todo,
            paths,
            version,
            main,
        } => {
            if !todo && paths.is_empty() {
                return Err(Box::new(TellReport {
                    outcome: TellOutcome::NoPaths,
                    answer: json!({
                        "ok": false,
                        "error": "no_paths",
                        "message": "知道就行的附注必须挂在文件上（paths）"
                    }),
                    command: None,
                }));
            }
            if todo {
                args.push("--todo");
            }
            if !paths.is_empty() {
                args.extend(["--paths-from", "-"]);
                stdin_text = Some(paths.iter().map(|p| format!("{p}\n")).collect());
            }
            args.extend(["--text", text]);
            if let Some(v) = version {
                args.extend(["--version", v]);
            }
            if let Some(m) = main {
                args.extend(["--main", m]);
            }
        }
        TellAction::Confirm { version, main } => {
            if let Some(v) = version {
                args.extend(["--version", v]);
            }
            if let Some(m) = main {
                args.extend(["--main", m]);
            }
        }
        TellAction::Checking => args.push("--checking"),
        TellAction::Clear => args.push("--clear"),
    }
    Ok((args, stdin_text))
}

fn resolve_target<F>(
    cwd: &Path,
    target: TellTarget<'_>,
    allow_remote: bool,
    run: &mut F,
) -> Result<ResolvedTarget, Box<TellReport>>
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    match target {
        TellTarget::LocalDir(dir) => Ok(ResolvedTarget::Local(dir.to_string())),
        TellTarget::RemoteChange(change) => {
            if allow_remote {
                Ok(ResolvedTarget::Remote {
                    change: change.to_string(),
                    resolved: None,
                })
            } else {
                Err(Box::new(simple_report(TellOutcome::DirRemote, Value::Null)))
            }
        }
        TellTarget::Change(change) => {
            let exec = match run(cwd, &["show", change, "--json"], None) {
                Ok(exec) => exec,
                Err(msg) => {
                    return Err(Box::new(simple_report(
                        TellOutcome::DirUnknown,
                        json!({"ok": false, "error": "aigit", "message": msg}),
                    )));
                }
            };
            let shown: Value = serde_json::from_slice(&exec.stdout).unwrap_or(Value::Null);
            if !exec.ok || !crate::center::is_ok_response(&shown) {
                return Err(Box::new(simple_report(TellOutcome::DirUnknown, shown)));
            }
            let full_change = shown["change"]["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(change)
                .to_string();
            match parse_change_side(&shown["dir"]) {
                Ok(Side::Here(dir)) => Ok(ResolvedTarget::Local(dir)),
                Ok(Side::Remote { machine, path }) => {
                    if allow_remote {
                        Ok(ResolvedTarget::Remote {
                            change: full_change,
                            resolved: Some((machine, path)),
                        })
                    } else {
                        Err(Box::new(simple_report(TellOutcome::DirRemote, shown)))
                    }
                }
                Err("dir_gone") => Err(Box::new(simple_report(TellOutcome::DirGone, shown))),
                Err(_) => Err(Box::new(simple_report(TellOutcome::DirUnknown, shown))),
            }
        }
    }
}

fn simple_report(outcome: TellOutcome, answer: Value) -> TellReport {
    TellReport {
        outcome,
        answer,
        command: None,
    }
}

fn run_local<F>(
    cwd: &Path,
    dir: &str,
    tell_args: &[&str],
    input: Option<&[u8]>,
    run: &mut F,
) -> TellReport
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    let mut full = Vec::with_capacity(tell_args.len() + 5);
    full.extend(["-C", dir, "agent", "tell"]);
    full.extend_from_slice(tell_args);
    full.push("--json");
    let command = Some(format!("aigit {}", full.join(" ")));

    let exec = match run(cwd, &full, input) {
        Ok(exec) => exec,
        Err(message) => {
            return TellReport {
                outcome: TellOutcome::Failed {
                    code: "aigit".to_string(),
                    message,
                },
                answer: Value::Null,
                command,
            };
        }
    };
    let answer: Value = serde_json::from_slice(&exec.stdout).unwrap_or(Value::Null);
    let outcome = classify_local_response(exec.ok, &answer, &exec.stderr);
    TellReport {
        outcome,
        answer,
        command,
    }
}

fn run_remote<F>(
    cwd: &Path,
    change: &str,
    resolved: Option<(&str, &str)>,
    tell_args: &[&str],
    stdin_text: Option<&str>,
    confirm_only: bool,
    run: &mut F,
) -> TellReport
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    let mut child_args = Vec::with_capacity(tell_args.len() + 3);
    child_args.extend(["agent", "tell"]);
    child_args.extend_from_slice(tell_args);
    child_args.push("--json");

    let mut payload = json!({
        "change": change,
        "args": child_args,
    });
    if let Some((machine, dir)) = resolved {
        payload["machine"] = json!(machine);
        payload["dir"] = json!(dir);
    }
    if let Some(s) = stdin_text {
        payload["stdin"] = json!(s);
    }
    if confirm_only {
        payload["meta"] = json!({"confirm_only": true});
    }
    let body = payload.to_string();
    let full = ["upstream", "at", "--input-json", "--json"];
    let command = Some(format!(
        "aigit upstream at {change} -- {}",
        child_args.join(" ")
    ));

    let exec = match run(cwd, &full, Some(body.as_bytes())) {
        Ok(exec) => exec,
        Err(message) => {
            return TellReport {
                outcome: TellOutcome::DirRemote,
                answer: json!({"ok": false, "error": "aigit", "message": message}),
                command,
            };
        }
    };
    let answer: Value = serde_json::from_slice(&exec.stdout).unwrap_or(Value::Null);
    let outcome = classify_remote_response(exec.ok, &answer, &exec.stderr);
    TellReport {
        outcome,
        answer,
        command,
    }
}

/// 按内核结构化错误码 `plugin_not_found` 判断是否缺少插件（含 `aigit upstream at` 在本机
/// 转发子错误时的 `data.name` / `data.child.data.name`），不再匹配报错里的中文文字。
fn is_missing_plugin(answer: &Value, name: &str) -> bool {
    let err_code = answer["data"]["error"]
        .as_str()
        .or_else(|| answer["error"].as_str());
    if err_code != Some("plugin_not_found") {
        return false;
    }
    let found = answer["data"]["name"]
        .as_str()
        .or_else(|| answer["data"]["child"]["data"]["name"].as_str());
    found.is_none_or(|n| n == name)
}

fn best_message(answer: &Value, stderr: &str) -> String {
    if let Some(m) = answer["message"]
        .as_str()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        return m.to_string();
    }
    let trimmed = stderr.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    "aigit agent tell 没有成功".to_string()
}

fn classify_local_response(ok: bool, answer: &Value, stderr: &str) -> TellOutcome {
    if ok && crate::center::is_ok_response(answer) {
        return TellOutcome::Delivered {
            confirmed: answer["confirmed"] == Value::Bool(true),
        };
    }
    if is_missing_plugin(answer, "agent") {
        return TellOutcome::NoAgent;
    }
    if answer["error"].as_str() == Some("no_paths") {
        return TellOutcome::NoPaths;
    }
    let code = answer["error"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("tell_failed")
        .to_string();
    TellOutcome::Failed {
        code,
        message: best_message(answer, stderr),
    }
}

fn classify_remote_response(ok: bool, answer: &Value, stderr: &str) -> TellOutcome {
    if ok && crate::center::is_ok_response(answer) {
        if answer["ran"] == Value::Bool(true) {
            let child = answer["output"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
                .unwrap_or(Value::Null);
            return TellOutcome::Delivered {
                confirmed: child["confirmed"] == Value::Bool(true),
            };
        }
        if let Some(mail_id) = answer["id"].as_i64().or_else(|| answer["mail"].as_i64()) {
            return TellOutcome::Queued {
                mail_id,
                mail_box: answer["mail_box"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                machine: answer["machine"].as_str().unwrap_or("").to_string(),
                dir: answer["dir"].as_str().unwrap_or("").to_string(),
            };
        }
        return TellOutcome::DirRemote;
    }
    let ran_locally = answer["data"]["ran"] == Value::Bool(true);
    let err_code = answer["data"]["error"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| answer["error"].as_str().filter(|s| !s.is_empty()));
    if ran_locally {
        if is_missing_plugin(answer, "agent") {
            return TellOutcome::NoAgent;
        }
        if err_code == Some("no_paths") {
            return TellOutcome::NoPaths;
        }
        let code = err_code.unwrap_or("tell_failed").to_string();
        return TellOutcome::Failed {
            code,
            message: best_message(answer, stderr),
        };
    }
    match err_code {
        Some("dir_gone") => TellOutcome::DirGone,
        Some("dir_unknown") => TellOutcome::DirUnknown,
        _ => TellOutcome::DirRemote,
    }
}
