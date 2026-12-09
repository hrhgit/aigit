//! 统一的送话接口：按改动或工作目录经 `aigit agent tell` / `aigit upstream at` 向 agent 交话、
//! 确认前提、标记重查或撤回，并查询远端信箱回执（`aigit upstream mail show`）。
//!
//! 路径统一经 `--paths-from -` 从标准输入传递（避免命令行过长或路径含特殊字符）；
//! 本机调用自带 `--json`，未装 `aigit-agent` 时由内核返回 `plugin_not_found` 直接归类为
//! [`TellOutcome::NoAgent`]，不再手扫 `PATH`。

use crate::aigit::{self, Place, parse_change_place};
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
    /// 远端目录已放进 `aigit-upstream` 信箱（`ran: false`），附信件号与目标位置。
    Queued {
        mail_id: i64,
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

/// `aigit upstream mail show <号> --json` 报告的信件终态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailState {
    /// 明确回报为 `state == "done"`。
    Done,
    /// 仍是 `new`/`taken`、`failed`/`aborted`（即使已 `dismiss`）、`not_found` 或查不通。
    NotDone,
    /// 远端机器回报目标目录已不存在（`dir_gone`，即使已 `dismiss`）。
    DirGone,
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
        Err(report) => return report,
    };
    let resolved = match resolve_target(cwd, req.target, req.allow_remote, &mut run) {
        Ok(target) => target,
        Err(report) => return report,
    };
    let input = stdin_text.as_deref().map(str::as_bytes);
    match resolved {
        ResolvedTarget::Local(dir) => run_local(cwd, &dir, &tell_args, input, &mut run),
        ResolvedTarget::Remote(change) => run_remote(cwd, &change, &tell_args, input, &mut run),
    }
}

/// 查远端信箱单封信的精确状态（`aigit upstream mail show <id> --json`），
/// 区分明确 `done`、`dir_gone` 与其他未完成/失败/查不到的情况（不把 `dismiss` 误当成 `done`）。
pub fn upstream_mail_state(cwd: &Path, mail_id: i64) -> MailState {
    let id_text = mail_id.to_string();
    let Some((true, said)) = aigit::json(cwd, &["upstream", "mail", "show", &id_text, "--json"])
    else {
        return MailState::NotDone;
    };
    parse_mail_state(&said)
}

pub(crate) fn parse_mail_state(said: &Value) -> MailState {
    if said["ok"] != true {
        return MailState::NotDone;
    }
    match said["state"].as_str() {
        Some("done") => MailState::Done,
        Some("dir_gone") => MailState::DirGone,
        _ => MailState::NotDone,
    }
}

enum ResolvedTarget {
    Local(String),
    Remote(String),
}

fn build_tell_args<'a>(
    key: &'a str,
    action: TellAction<'a>,
) -> Result<(Vec<&'a str>, Option<String>), TellReport> {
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
                return Err(TellReport {
                    outcome: TellOutcome::NoPaths,
                    answer: json!({
                        "ok": false,
                        "error": "no_paths",
                        "message": "知道就行的附注必须挂在文件上（paths）"
                    }),
                    command: None,
                });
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
) -> Result<ResolvedTarget, TellReport>
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    match target {
        TellTarget::LocalDir(dir) => Ok(ResolvedTarget::Local(dir.to_string())),
        TellTarget::RemoteChange(change) => {
            if allow_remote {
                Ok(ResolvedTarget::Remote(change.to_string()))
            } else {
                Err(simple_report(TellOutcome::DirRemote, Value::Null))
            }
        }
        TellTarget::Change(change) => {
            let exec = match run(cwd, &["show", change, "--json"], None) {
                Ok(exec) => exec,
                Err(msg) => {
                    return Err(simple_report(
                        TellOutcome::DirUnknown,
                        json!({"ok": false, "error": "aigit", "message": msg}),
                    ));
                }
            };
            let shown: Value = serde_json::from_slice(&exec.stdout).unwrap_or(Value::Null);
            if !exec.ok || shown["ok"] == Value::Bool(false) {
                return Err(simple_report(TellOutcome::DirUnknown, shown));
            }
            match parse_change_place(&shown["dir"]) {
                Ok(Place::Here(dir)) => Ok(ResolvedTarget::Local(dir)),
                Ok(Place::Remote { .. }) => {
                    if allow_remote {
                        Ok(ResolvedTarget::Remote(change.to_string()))
                    } else {
                        Err(simple_report(TellOutcome::DirRemote, shown))
                    }
                }
                Err("dir_gone") => Err(simple_report(TellOutcome::DirGone, shown)),
                Err(_) => Err(simple_report(TellOutcome::DirUnknown, shown)),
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
    let command = Some(format!("aigit {}", full.join(" ")));
    full.push("--json");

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
    tell_args: &[&str],
    input: Option<&[u8]>,
    run: &mut F,
) -> TellReport
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    let mut full = Vec::with_capacity(tell_args.len() + 8);
    full.extend(["upstream", "at", change]);
    if input.is_some() {
        full.push("--stdin");
    }
    full.extend(["--json", "--", "agent", "tell"]);
    full.extend_from_slice(tell_args);
    let command = Some(format!("aigit {}", full.join(" ")));

    let exec = match run(cwd, &full, input) {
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

fn is_missing_plugin(answer: &Value, stderr: &str, name: &str) -> bool {
    let program = format!("aigit-{name}");
    let needle = format!("没有找到程序 {program}");
    let by_code = answer["error"].as_str() == Some("plugin_not_found")
        && answer["data"]["name"]
            .as_str()
            .is_none_or(|found| found == name);
    by_code
        || answer["message"]
            .as_str()
            .is_some_and(|m| m.contains(&needle))
        || stderr.contains(&needle)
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
    if ok && answer["ok"] != Value::Bool(false) {
        return TellOutcome::Delivered {
            confirmed: answer["confirmed"] == Value::Bool(true),
        };
    }
    if is_missing_plugin(answer, stderr, "agent") {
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
    let ran_locally = answer["ran"] == Value::Bool(true);
    if ok && answer["ok"] == Value::Bool(true) {
        if ran_locally {
            let child = answer["output"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
                .unwrap_or(Value::Null);
            return TellOutcome::Delivered {
                confirmed: child["confirmed"] == Value::Bool(true),
            };
        }
        if let Some(mail_id) = answer["mail"].as_i64() {
            return TellOutcome::Queued {
                mail_id,
                machine: answer["machine"].as_str().unwrap_or("").to_string(),
                dir: answer["dir"].as_str().unwrap_or("").to_string(),
            };
        }
        return TellOutcome::DirRemote;
    }
    if ran_locally {
        if is_missing_plugin(answer, stderr, "agent") {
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
        return TellOutcome::Failed {
            code,
            message: best_message(answer, stderr),
        };
    }
    match answer["error"].as_str() {
        Some("dir_gone") => TellOutcome::DirGone,
        Some("dir_unknown") => TellOutcome::DirUnknown,
        _ => TellOutcome::DirRemote,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_json(v: Value) -> Result<TellExec, String> {
        Ok(TellExec {
            ok: true,
            stdout: v.to_string().into_bytes(),
            stderr: String::new(),
        })
    }

    fn err_json(v: Value) -> Result<TellExec, String> {
        Ok(TellExec {
            ok: false,
            stdout: v.to_string().into_bytes(),
            stderr: String::new(),
        })
    }

    #[test]
    fn send_tell_local_uses_paths_from_stdin_and_classifies_errors() {
        let mut seen_args: Vec<Vec<String>> = vec![];
        let mut seen_stdin: Vec<Option<String>> = vec![];
        let paths = vec!["src/a.rs".to_string(), "src/b.rs".to_string()];
        let req = TellReq {
            target: TellTarget::LocalDir("/work/a"),
            key: "demo",
            action: TellAction::Say {
                text: "please fix",
                todo: true,
                paths: &paths,
                version: Some("v1"),
                main: Some("m1"),
            },
            allow_remote: false,
        };
        let report = send_tell_with(Path::new("."), &req, |_, args, stdin| {
            seen_args.push(args.iter().map(|s| (*s).to_string()).collect());
            seen_stdin.push(stdin.map(|b| String::from_utf8_lossy(b).into_owned()));
            ok_json(json!({"ok": true, "waiting": true}))
        });
        assert_eq!(report.outcome, TellOutcome::Delivered { confirmed: false });
        assert_eq!(report.outcome.held_reason(), None);
        assert_eq!(
            seen_args[0],
            vec![
                "-C",
                "/work/a",
                "agent",
                "tell",
                "--key",
                "demo",
                "--todo",
                "--paths-from",
                "-",
                "--text",
                "please fix",
                "--version",
                "v1",
                "--main",
                "m1",
                "--json"
            ]
        );
        assert_eq!(seen_stdin[0].as_deref(), Some("src/a.rs\nsrc/b.rs\n"));

        // Non-todo with empty paths rejected upfront as NoPaths without spawning aigit.
        let mut called = false;
        let no_paths = TellReq {
            target: TellTarget::LocalDir("/work/a"),
            key: "demo",
            action: TellAction::Say {
                text: "note",
                todo: false,
                paths: &[],
                version: None,
                main: None,
            },
            allow_remote: false,
        };
        let r = send_tell_with(Path::new("."), &no_paths, |_, _, _| {
            called = true;
            ok_json(json!({"ok": true}))
        });
        assert!(!called);
        assert_eq!(r.outcome, TellOutcome::NoPaths);
        assert_eq!(r.outcome.held_reason(), Some("no_paths"));

        // plugin_not_found -> NoAgent.
        let r = send_tell_with(Path::new("."), &req, |_, _, _| {
            err_json(json!({
                "ok": false,
                "error": "plugin_not_found",
                "message": "不认识的命令：agent（没有找到程序 aigit-agent）",
                "data": {"name": "agent", "program": "aigit-agent"}
            }))
        });
        assert_eq!(r.outcome, TellOutcome::NoAgent);
        assert_eq!(r.outcome.held_reason(), Some("no_agent"));

        // Other error -> Failed -> held_reason "tell_failed".
        let r = send_tell_with(Path::new("."), &req, |_, _, _| {
            err_json(json!({"ok": false, "error": "busy", "message": "locked"}))
        });
        assert_eq!(
            r.outcome,
            TellOutcome::Failed {
                code: "busy".into(),
                message: "locked".into()
            }
        );
        assert_eq!(r.outcome.held_reason(), Some("tell_failed"));
    }

    #[test]
    fn send_tell_by_change_routes_local_and_remote_and_handles_upstream_at_contract() {
        let paths = vec!["a.rs".to_string()];
        let req = TellReq {
            target: TellTarget::Change("12345678"),
            key: "k",
            action: TellAction::Say {
                text: "hi",
                todo: true,
                paths: &paths,
                version: None,
                main: Some("m0"),
            },
            allow_remote: true,
        };

        // 1. Remote change + upstream at succeeds with mail id.
        let mut calls = vec![];
        let r = send_tell_with(Path::new("."), &req, |_, args, stdin| {
            calls.push((
                args.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
                stdin.map(|b| String::from_utf8_lossy(b).into_owned()),
            ));
            if args[0] == "show" {
                ok_json(json!({
                    "ok": true,
                    "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
                }))
            } else {
                ok_json(json!({
                    "ok": true,
                    "ran": false,
                    "mail": 42,
                    "machine": "m-far",
                    "dir": "/far/w"
                }))
            }
        });
        assert_eq!(
            r.outcome,
            TellOutcome::Queued {
                mail_id: 42,
                machine: "m-far".into(),
                dir: "/far/w".into(),
            }
        );
        assert_eq!(r.outcome.mail_id(), Some(42));
        assert_eq!(
            calls[1].0,
            vec![
                "upstream",
                "at",
                "12345678",
                "--stdin",
                "--json",
                "--",
                "agent",
                "tell",
                "--key",
                "k",
                "--todo",
                "--paths-from",
                "-",
                "--text",
                "hi",
                "--main",
                "m0",
            ]
        );
        assert_eq!(calls[1].1.as_deref(), Some("a.rs\n"));

        // 2. Remote change when allow_remote == false -> DirRemote without calling upstream.
        let mut no_remote_req = req;
        no_remote_req.allow_remote = false;
        let mut count = 0;
        let r = send_tell_with(Path::new("."), &no_remote_req, |_, _, _| {
            count += 1;
            ok_json(json!({
                "ok": true,
                "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
            }))
        });
        assert_eq!(count, 1);
        assert_eq!(r.outcome, TellOutcome::DirRemote);

        // 3. Remote change when upstream plugin is not installed -> DirRemote (not NoAgent).
        let r = send_tell_with(Path::new("."), &req, |_, args, _| {
            if args[0] == "show" {
                ok_json(json!({
                    "ok": true,
                    "dir": {"machine": "m-far", "path": "/far/w", "gone": null}
                }))
            } else {
                err_json(json!({
                    "ok": false,
                    "error": "plugin_not_found",
                    "message": "不认识的命令：upstream（没有找到程序 aigit-upstream）",
                    "data": {"name": "upstream", "program": "aigit-upstream"}
                }))
            }
        });
        assert_eq!(r.outcome, TellOutcome::DirRemote);

        // 4. RemoteChange actually ran locally via upstream at and failed with missing agent -> NoAgent.
        let r = send_tell_with(
            Path::new("."),
            &TellReq {
                target: TellTarget::RemoteChange("12345678"),
                ..req
            },
            |_, _, _| {
                err_json(json!({
                    "ok": false,
                    "error": "plugin_not_found",
                    "message": "不认识的命令：agent（没有找到程序 aigit-agent）",
                    "ran": true,
                    "data": {"ran": true, "code": 1}
                }))
            },
        );
        assert_eq!(r.outcome, TellOutcome::NoAgent);

        // 5. Confirm parses `confirmed: true` both locally and when `upstream at` ran locally.
        let confirm = TellReq {
            target: TellTarget::RemoteChange("12345678"),
            key: "k",
            action: TellAction::Confirm {
                version: None,
                main: Some("m2"),
            },
            allow_remote: true,
        };
        let r = send_tell_with(Path::new("."), &confirm, |_, _, _| {
            ok_json(json!({
                "ok": true,
                "ran": true,
                "output": "{\"ok\":true,\"confirmed\":true}\n"
            }))
        });
        assert_eq!(r.outcome, TellOutcome::Delivered { confirmed: true });
        assert!(r.outcome.confirmed());

        // 6. Mail state parsing matches `aigit upstream mail show <id> --json`.
        assert_eq!(
            parse_mail_state(&json!({"ok": true, "state": "done"})),
            MailState::Done
        );
        assert_eq!(
            parse_mail_state(&json!({"ok": true, "state": "dir_gone", "dismissed": 123})),
            MailState::DirGone
        );
        assert_eq!(
            parse_mail_state(&json!({"ok": true, "state": "failed", "dismissed": 123})),
            MailState::NotDone
        );
        assert_eq!(
            parse_mail_state(&json!({"ok": false, "error": "not_found"})),
            MailState::NotDone
        );
    }
}
