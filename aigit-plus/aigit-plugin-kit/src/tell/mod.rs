//! 指定工作目录和完整会话地址，文本和路径经标准输入交给 say。
#[cfg(test)]
mod tests;

use crate::aigit::{self, parse_change_dir};
use serde_json::{Value, json};
use std::path::Path;

/// 送话的目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellTarget<'a> {
    /// 按改动号自动定位：先查 `aigit show <改动> --json`，本机目录走 `aigit -C <目录> agent say`。
    Change(&'a str),
    /// 调用方已知本机工作目录，直接走 `aigit -C <目录> agent say`。
    LocalDir(&'a str),
}

/// 工作目录只决定把请求送到哪里。收件人在写入提醒时确定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellRecipient<'a> {
    Id(&'a str),
}

/// 要对这个键做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TellAction<'a> {
    /// 交一句话（`--text`），可选 `--todo`、挂接路径（自动走 `--paths-from -`）与前提（`--version`/`--main`）。
    Say {
        to: TellRecipient<'a>,
        text: &'a str,
        todo: bool,
        paths: &'a [String],
    },
    /// 撤回先前的话（`--clear`）。
    Clear,
}

/// 一次送话请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TellReq<'a> {
    pub target: TellTarget<'a>,
    pub key: &'a str,
    pub action: TellAction<'a>,
}

/// 送话结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TellOutcome {
    /// 本机已送达。
    /// `confirmed` 为 `true` 表示回答里有 `"confirmed": true`（前提确认命中原话）。
    Delivered { confirmed: bool },
    /// 本机未安装 `aigit-agent`（内核返回 `plugin_not_found`）。
    NoAgent,
    /// 非 `--todo` 附注没有附带任何路径（提前拒绝或 `aigit-agent` 报 `no_paths`）。
    NoPaths,
    /// 目标工作目录已删除（`dir_gone`）。
    DirGone,
    /// 目标在别的机器上（`dir.gone` 为 `null`），本机无法直接送达。
    DirRemote,
    /// 改动未记录工作目录或查不到（`dir_unknown`）。
    DirUnknown,
    /// 其他失败，保留结构化错误码和说明文字。
    Failed { code: String, message: String },
}

impl TellOutcome {
    /// 是否已送达。
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Delivered { .. })
    }

    /// 本机前提确认是否命中了原话。
    pub fn confirmed(&self) -> bool {
        matches!(self, Self::Delivered { confirmed: true })
    }

    /// 映射到 `docs/plugins/conventions.md` 统一的 `held[].reason` 字段；成功时是 `None`。
    pub fn held_reason(&self) -> Option<&'static str> {
        match self {
            Self::Delivered { .. } => None,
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
    if let TellAction::Say {
        todo: false,
        paths: [],
        ..
    } = req.action
    {
        return simple_report(
            TellOutcome::NoPaths,
            json!({
                "ok":false,"error":"no_paths","message":"知道就行的附注必须挂在文件上（paths）"
            }),
        );
    }
    let (op, args) = match req.action {
        TellAction::Clear => ("recall", json!({"from":"message","key":req.key})),
        TellAction::Say {
            to: TellRecipient::Id(to),
            text,
            todo,
            paths,
        } => {
            let mut when = Vec::new();
            if !paths.is_empty() {
                when.push(json!({"type":"tool.*","path":paths}));
            }
            if todo {
                when.extend([json!("turn.end"), json!("idle")]);
            }
            (
                "say",
                json!({"from":"message","key":req.key,"to":to,"text":text,"need":if todo{"act"}else{"read"},"when":when}),
            )
        }
    };
    let dir = match resolve_target(cwd, req.target, &mut run) {
        Ok(dir) => dir,
        Err(report) => return *report,
    };
    run_local(
        cwd,
        &dir,
        &[op, "--input"],
        Some(args.to_string().as_bytes()),
        &mut run,
    )
}

fn resolve_target<F>(
    cwd: &Path,
    target: TellTarget<'_>,
    run: &mut F,
) -> Result<String, Box<TellReport>>
where
    F: FnMut(&Path, &[&str], Option<&[u8]>) -> Result<TellExec, String>,
{
    match target {
        TellTarget::LocalDir(dir) => Ok(dir.to_string()),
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
            match parse_change_dir(&shown["dir"]) {
                Ok(dir) => Ok(dir),
                Err("dir_remote") => Err(Box::new(simple_report(TellOutcome::DirRemote, shown))),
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
    full.extend(["-C", dir, "agent"]);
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

/// 按内核结构化错误码 `plugin_not_found` 判断是否缺少插件，不再匹配报错里的中文文字。
fn is_missing_plugin(answer: &Value, name: &str) -> bool {
    if answer["error"].as_str() != Some("plugin_not_found") {
        return false;
    }
    answer["data"]["name"].as_str().is_none_or(|n| n == name)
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
    "aigit agent say 没有成功".to_string()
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
