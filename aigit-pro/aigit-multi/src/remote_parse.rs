//! 远端输出解析与错误分类（`offline` / `timeout` / `auth` / `refs_refused` / `remote_error`）
//! 以及唯一一处 `PushItemStatus::Rejected` 错误映射。

use crate::refs;
use crate::{Error, Repo};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// `ask` 返回的远端引用现状（常规轮只问共有主干与现状单；`install` 另含全部 `refs/heads/*`）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteRefs {
    pub main: Option<String>,
    pub heads: BTreeMap<String, String>,
    pub machines: BTreeMap<String, String>,
}

/// 一条拉取映射：远端引用 -> 本机目标引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchSpec {
    pub remote_ref: String,
    pub local_ref: String,
}

/// 一次推送里的一条条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOp {
    /// 往后接（不强推）。
    FastForward { commit: String, remote_ref: String },
    /// 带条件地换（`--force-with-lease=<ref>:<expect>`；`None` 表示期望远端没有该引用）。
    ReplaceWithLease {
        commit: String,
        remote_ref: String,
        expect_oid: Option<String>,
    },
    /// 删除远端引用。
    Delete { remote_ref: String },
}

/// 单个引用被远端拒绝的具体原因分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectKind {
    /// `--force-with-lease` 期望值对不上（`stale info`）。
    StaleLease,
    /// 非快进（别人先推了 `main`）。
    NonFastForward,
    /// 远端钩子或策略拒收该引用（`[remote rejected]`）。
    RemoteRejected,
    /// 其它拒绝原因。
    Other,
}

/// 单条推送的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushItemStatus {
    Ok,
    Rejected { kind: RejectKind, summary: String },
}

impl PushItemStatus {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// 单条推送条目与它的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushItemResult {
    pub remote_ref: String,
    pub status: PushItemStatus,
}

/// 一次 `push` 的逐条结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushReport {
    pub items: Vec<PushItemResult>,
    pub stderr: String,
}

impl PushReport {
    /// 多条回执按引用名匹配，避免按条重复扫整份报告。与 status_of 一样取首条。
    pub(crate) fn by_ref(&self) -> std::collections::HashMap<&str, &PushItemStatus> {
        self.items
            .iter()
            .rev()
            .map(|item| (item.remote_ref.as_str(), &item.status))
            .collect()
    }

    pub fn status_of(&self, remote_ref: &str) -> Option<&PushItemStatus> {
        self.items
            .iter()
            .find(|i| i.remote_ref == remote_ref)
            .map(|i| &i.status)
    }
}

/// 远端错误分类加上 `fetch` 专用的引用缺失分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// 连不上（断网、DNS 失败、连接被拒、回答丢失、本地离线目录不存在）。
    Offline(String),
    /// 单条远端 git 命令超过 `aigit-multi.remoteTimeout`，已终止整棵进程树。
    Timeout(String),
    /// 连上了但整件事不让做（没权限、认证失败、主机密钥不对、仓库不存在、只读）。
    Auth(String),
    /// 自托管门禁的结构化拒绝，保留检查程序给出的原因。
    Gate(String),
    /// 连接和别的引用都好，只是 `refs/aigit/*` 不收。
    RefsRefused(String),
    /// 认不出来的远端错误，原样带上 git 的话，不归到 `offline`。
    RemoteError(String),
    /// `git fetch` 指定的某个远端引用已不存在（仅拉取用）。
    MissingRef(String),
}

impl RemoteError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Offline(_) => "offline",
            Self::Timeout(_) => "timeout",
            Self::Auth(_) => "auth",
            Self::Gate(_) => "gate",
            Self::RefsRefused(_) => "refs_refused",
            Self::RemoteError(_) | Self::MissingRef(_) => "remote_error",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Offline(m)
            | Self::Timeout(m)
            | Self::Gate(m)
            | Self::Auth(m)
            | Self::RefsRefused(m)
            | Self::RemoteError(m)
            | Self::MissingRef(m) => m,
        }
    }

    pub fn into_error(self) -> Error {
        Error::new(self.code(), self.message().to_string())
    }
}

/// 同步步骤的错误：区分远端错（保留 `offline`/`timeout`/`auth`/`refs_refused` 分类）与本机错。
#[derive(Debug)]
pub enum SyncError {
    Remote(RemoteError),
    Local(Error),
}

impl SyncError {
    pub fn into_error(self) -> Error {
        match self {
            Self::Remote(r) => r.into_error(),
            Self::Local(e) => e,
        }
    }
}

impl From<RemoteError> for SyncError {
    fn from(e: RemoteError) -> Self {
        Self::Remote(e)
    }
}

impl From<Error> for SyncError {
    fn from(e: Error) -> Self {
        Self::Local(e)
    }
}

/// 解析 `git ls-remote` 输出（只提取共有主干和机器现状单）。
pub fn parse_ls_remote(stdout: &str, main_ref: &str) -> RemoteRefs {
    let mut out = RemoteRefs::default();
    for line in stdout.lines() {
        let Some((oid, refname)) = line.split_once('\t') else {
            continue;
        };
        let oid = oid.trim();
        let refname = refname.trim();
        if oid.is_empty() || refname.is_empty() {
            continue;
        }
        if refname == main_ref {
            out.main = Some(oid.to_string());
        }
        if let Some(branch) = refs::parse_head_ref(refname) {
            out.heads.insert(branch.to_string(), oid.to_string());
        } else if let Some(machine) = refs::parse_machine_ref(refname) {
            out.machines.insert(machine.to_string(), oid.to_string());
        }
    }
    out
}

/// 解析 `git ls-remote <remote> refs/aigit/v/*` 输出，返回全部合法版本引用名。
pub fn parse_version_ls_remote(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let Some((_, refname)) = line.split_once('\t') else {
            continue;
        };
        let refname = refname.trim();
        if refs::parse_version_ref(refname).is_some() {
            out.push(refname.to_string());
        }
    }
    out
}

/// 解析 `git push --porcelain` 输出（不去掉行首空格，因为 `' '` 表示快进成功）。
pub fn parse_push_porcelain(stdout: &str) -> Vec<PushItemResult> {
    let mut items = Vec::new();
    for line in stdout.lines() {
        if line.starts_with("To ") || line == "Done" || line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let (Some(flag), Some(refs_col), Some(summary)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let remote_ref = refs_col
            .split_once(':')
            .map_or(refs_col, |(_, dst)| dst)
            .to_string();
        let status = match flag {
            " " | "+" | "-" | "*" | "=" => PushItemStatus::Ok,
            "!" => PushItemStatus::Rejected {
                kind: classify_reject_summary(summary),
                summary: summary.to_string(),
            },
            _ => continue,
        };
        items.push(PushItemResult { remote_ref, status });
    }
    items
}

fn classify_reject_summary(summary: &str) -> RejectKind {
    let lower = summary.to_ascii_lowercase();
    if lower.contains("stale info") {
        RejectKind::StaleLease
    } else if lower.contains("non-fast-forward") || lower.contains("fetch first") {
        RejectKind::NonFastForward
    } else if lower.contains("remote rejected")
        || lower.contains("hook declined")
        || lower.contains("prohibited")
        || lower.contains("denied")
    {
        RejectKind::RemoteRejected
    } else {
        RejectKind::Other
    }
}

/// Git 的 sideband 可给每一行加前缀，只识别服务端约定的 v1 JSON 标记。
pub(crate) fn server_error(stderr: &str) -> Option<RemoteError> {
    for line in stderr.lines() {
        let Some((_, body)) = line.split_once("AIGIT-REJECT ") else {
            continue;
        };
        let Ok(reply) = serde_json::from_str::<serde_json::Value>(body.trim()) else {
            continue;
        };
        if reply["protocol"] != 1 {
            continue;
        }
        let message = reply["message"].as_str()?.to_string();
        return Some(match reply["error"].as_str()? {
            "identity" => RemoteError::Auth(message),
            "gate" | "protected" | "check_error" => RemoteError::Gate(message),
            _ => RemoteError::RemoteError(message),
        });
    }
    None
}

/// 唯一一处把单条推送拒绝映射成 `RemoteError`（`auth` / `refs_refused` / `remote_error`）。
/// 调用方应先自行处理 `StaleLease` 与主干 `NonFastForward`。
pub fn map_push_rejection(
    remote_ref: &str,
    kind: RejectKind,
    summary: &str,
    stderr: &str,
) -> RemoteError {
    let lower_err = stderr.to_ascii_lowercase();
    let lower_sum = summary.to_ascii_lowercase();
    let hint = stderr_hint(stderr);
    let stderr_auth = matches!(classify_remote_stderr(stderr, "push"), RemoteError::Auth(_))
        || lower_err.contains("unable to create temporary object directory");
    if stderr_auth {
        return RemoteError::Auth(format!(
            "远端拒绝写入 {remote_ref}（{summary}）：修好远端权限或只读状态{hint}"
        ));
    }
    if lower_sum.contains("unpacker error") || lower_err.contains("remote unpack failed") {
        return RemoteError::RemoteError(format!("推送 {remote_ref} 失败（{summary}）{hint}"));
    }
    if kind == RejectKind::RemoteRejected && remote_ref.starts_with("refs/aigit/") {
        return RemoteError::RefsRefused(format!(
            "远端不收 {remote_ref}（{summary}）：换一个支持自定义引用的远端，或改用 --main-only{hint}"
        ));
    }
    RemoteError::RemoteError(format!("推送 {remote_ref} 被拒（{summary}）{hint}"))
}

/// 从 `LC_ALL=C` 下的 git stderr 区分 `Auth`、`MissingRef`、`Offline` 与 `RemoteError`。
/// 认不出来的错误原样归 `RemoteError`，不归到 `Offline`。
pub fn classify_remote_stderr(stderr: &str, action: &str) -> RemoteError {
    let trimmed = stderr.trim();
    let msg = if trimmed.is_empty() {
        format!("git {action} 失败")
    } else {
        trimmed.to_string()
    };
    let lower = trimmed.to_ascii_lowercase();

    if is_auth_stderr(&lower) {
        return RemoteError::Auth(msg);
    }
    if lower.contains("couldn't find remote ref") || lower.contains("remote ref does not exist") {
        return RemoteError::MissingRef(msg);
    }
    if is_offline_stderr(&lower) {
        return RemoteError::Offline(msg);
    }
    RemoteError::RemoteError(msg)
}

/// 在纯 stderr 分类的基础上，对本地路径裸仓库的“不存在（离线）”与“无权限（`chmod 000`）”再做一次核对。
pub fn classify_remote_error(repo: &Repo, remote: &str, stderr: &str, action: &str) -> RemoteError {
    let base = classify_remote_stderr(stderr, action);
    if !matches!(base, RemoteError::RemoteError(_)) {
        return base;
    }
    let lower = stderr.to_ascii_lowercase();
    if !lower.contains("does not appear to be a git repository")
        && !lower.contains("not a git repository")
    {
        return base;
    }
    let msg = base.message().to_string();
    let Ok(out) = repo.run(&["remote", "get-url", remote]) else {
        return RemoteError::RemoteError(msg);
    };
    if out.code != 0 {
        return RemoteError::RemoteError(msg);
    }
    let url = out.text();
    let Some(local_path) = local_remote_path(&url) else {
        return RemoteError::RemoteError(msg);
    };
    match fs::symlink_metadata(local_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => RemoteError::Offline(msg),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => RemoteError::Auth(msg),
        Ok(_) => match fs::read_dir(local_path) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied => RemoteError::Auth(msg),
            _ => RemoteError::Auth(msg),
        },
        Err(_) => RemoteError::RemoteError(msg),
    }
}

fn local_remote_path(url: &str) -> Option<&Path> {
    let trimmed = url.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        return Some(Path::new(rest));
    }
    if trimmed.contains("://") {
        return None;
    }
    if let Some((before, _)) = trimmed.split_once(':')
        && before.len() > 1
        && !before.contains('/')
        && !before.contains('\\')
    {
        // SCP 风格远端地址（如 git@host:repo.git）。
        return None;
    }
    Some(Path::new(trimmed))
}

fn is_auth_stderr(lower: &str) -> bool {
    lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
        || lower.contains("host key verification failed")
        || lower.contains("has been marked as read only")
        || lower.contains("repository not found")
        || (lower.contains("repository '") && lower.contains("' not found"))
        || lower.contains("not allowed to push")
        || lower.contains("unauthorized")
        || lower.contains("access denied")
        || lower.contains("not authorized")
        || lower.contains("write access to repository not granted")
        || lower.contains("returned error: 401")
        || lower.contains("returned error: 403")
        || lower.contains("http 401")
        || lower.contains("http 403")
        || lower.contains("forbidden")
        || lower.contains("read-only")
        || (lower.contains("remote: permission to ") && lower.contains("denied"))
}

fn is_offline_stderr(lower: &str) -> bool {
    lower.contains("could not resolve host")
        || lower.contains("unable to access")
        || lower.contains("failed to connect")
        || lower.contains("connection refused")
        || lower.contains("connection timed out")
        || lower.contains("connection reset")
        || lower.contains("network is unreachable")
        || lower.contains("no route to host")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("operation timed out")
        || lower.contains("early eof")
        || lower.contains("the remote end hung up unexpectedly")
        || lower.contains("no such file or directory")
}

pub(crate) fn stderr_hint(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| l.starts_with("remote:") || l.starts_with("error:") || l.starts_with("fatal:"))
        .map(|l| l.trim_start_matches("remote:").trim())
        .filter(|l| !l.is_empty())
        .take(2)
        .collect();
    if lines.is_empty() {
        String::new()
    } else {
        format!("（远端说：{}）", lines.join("；"))
    }
}
