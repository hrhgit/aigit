//! 和远端来往的一层：整个插件里只有这一个文件起 `git ls-remote`、`git fetch`、`git push`。
//!
//! 出错严格区分离线（`Offline`）、没权限（`Auth`）、某个引用被拒（`RefRejected` / 逐条推送结果）。
//! 故障注入开关（`AIGIT_TEST_PAUSE`、`AIGIT_TEST_ERRORPOINT`）也只在这一个文件里读。

pub use crate::refs::{
    local_remote_machine_ref, local_remote_machines_prefix, local_remote_version_ref,
    local_remote_versions_prefix, local_shared_main_ref, machine_ref, parse_remote_version_ref,
    parse_version_ref, remote_main_ref, version_ref,
};
use crate::{Error, Repo};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static ASK_COUNT: AtomicUsize = AtomicUsize::new(0);
static FETCH_COUNT: AtomicUsize = AtomicUsize::new(0);
static PUSH_COUNT: AtomicUsize = AtomicUsize::new(0);

/// 单次 `git fetch`/`git push` 携带的引用上限，避免 Windows 32 KiB 命令行限制。
const REFSPEC_CHUNK: usize = 150;

/// `ask` 返回的远端引用现状（只问共有主干与现状单，不列版本引用）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteRefs {
    pub main: Option<String>,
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

impl PushOp {
    pub fn remote_ref(&self) -> &str {
        match self {
            Self::FastForward { remote_ref, .. }
            | Self::ReplaceWithLease { remote_ref, .. }
            | Self::Delete { remote_ref } => remote_ref,
        }
    }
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

/// 一次 `push` 的逐条结果（不要求整批同成同败）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PushReport {
    pub items: Vec<PushItemResult>,
    pub stderr: String,
}

impl PushReport {
    pub fn status_of(&self, remote_ref: &str) -> Option<&PushItemStatus> {
        self.items
            .iter()
            .find(|i| i.remote_ref == remote_ref)
            .map(|i| &i.status)
    }

    pub fn all_ok(&self) -> bool {
        self.items.iter().all(|i| i.status.is_ok())
    }
}

/// 与远端通信层面的三类错误（加上本地杂项 `Other`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteError {
    /// 连不上（断网、远端路径不存在、超时、回答丢失）。
    Offline(String),
    /// 被远端拒绝认证或无权访问（401/403、SSH 密钥被拒等）。
    Auth(String),
    /// 单个引用被拒（供需要提升成错误的调用方使用）。
    RefRejected {
        remote_ref: String,
        kind: RejectKind,
        summary: String,
        detail: String,
    },
    /// 其它未能归类的错误。
    Other(String),
}

impl RemoteError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Offline(_) => "offline",
            Self::Auth(_) => "auth",
            Self::RefRejected { kind, .. } => match kind {
                RejectKind::RemoteRejected => "refs_refused",
                RejectKind::StaleLease => "stale_lease",
                RejectKind::NonFastForward => "non_fast_forward",
                RejectKind::Other => "ref_rejected",
            },
            Self::Other(_) => "remote",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Offline(m) | Self::Auth(m) | Self::Other(m) => m,
            Self::RefRejected { detail, .. } => detail,
        }
    }

    pub fn into_error(self) -> Error {
        Error::new(self.code(), self.message().to_string())
    }
}

/// 动作 1（问）：只问 `refs/heads/<branch>` 与 `refs/aigit/machines/*`，不列版本引用。
pub fn ask(
    repo: &Repo,
    remote: &str,
    branch: &str,
) -> std::result::Result<RemoteRefs, RemoteError> {
    let call_n = ASK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    maybe_pause("before_ask", call_n);
    let fault = check_errorpoint("ask", call_n);
    apply_before_fault(fault, "ask")?;

    let main_ref = remote_main_ref(branch);
    let out = repo
        .run(&["ls-remote", remote, &main_ref, "refs/aigit/machines/*"])
        .map_err(|e| RemoteError::Other(e.message))?;

    apply_after_fault(fault, "ask")?;
    maybe_pause("after_ask", call_n);

    if out.code != 0 {
        return Err(classify_remote_stderr(&out.stderr, "ls-remote"));
    }
    Ok(parse_ls_remote(&out.text(), &main_ref))
}

/// 动作 2（拉）：给一串 `(远端引用, 本机引用)`，一次 `git fetch --no-tags` 拉到位。
pub fn fetch(
    repo: &Repo,
    remote: &str,
    specs: &[FetchSpec],
) -> std::result::Result<(), RemoteError> {
    if specs.is_empty() {
        return Ok(());
    }
    let call_n = FETCH_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    maybe_pause("before_fetch", call_n);
    let fault = check_errorpoint("fetch", call_n);
    apply_before_fault(fault, "fetch")?;

    for chunk in specs.chunks(REFSPEC_CHUNK) {
        let mut args: Vec<String> = vec![
            "fetch".into(),
            "--no-tags".into(),
            "--no-recurse-submodules".into(),
            "--quiet".into(),
            remote.into(),
        ];
        for spec in chunk {
            args.push(format!("+{}:{}", spec.remote_ref, spec.local_ref));
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = repo.run(&refs).map_err(|e| RemoteError::Other(e.message))?;
        if out.code != 0 {
            apply_after_fault(fault, "fetch")?;
            maybe_pause("after_fetch", call_n);
            return Err(classify_remote_stderr(&out.stderr, "fetch"));
        }
    }

    apply_after_fault(fault, "fetch")?;
    maybe_pause("after_fetch", call_n);
    Ok(())
}

/// 动作 3（推）：一次 `git push --porcelain`（条目超上限时分批，现状单总在最后一批），
/// 逐条返回成了还是被拒（不要求整批同成同败）。
pub fn push(
    repo: &Repo,
    remote: &str,
    ops: &[PushOp],
) -> std::result::Result<PushReport, RemoteError> {
    if ops.is_empty() {
        return Ok(PushReport::default());
    }
    let call_n = PUSH_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    maybe_pause("before_push", call_n);
    let fault = check_errorpoint("push", call_n);
    apply_before_fault(fault, "push")?;

    let mut report = PushReport::default();
    for chunk in ops.chunks(REFSPEC_CHUNK) {
        let out = run_push_chunk(repo, remote, chunk)?;
        let items = parse_push_porcelain(&String::from_utf8_lossy(&out.stdout));
        if !out.stderr.is_empty() {
            if !report.stderr.is_empty() {
                report.stderr.push('\n');
            }
            report.stderr.push_str(out.stderr.trim());
        }
        if items.is_empty() && out.code != 0 {
            apply_after_fault(fault, "push")?;
            maybe_pause("after_push", call_n);
            return Err(classify_remote_stderr(&out.stderr, "push"));
        }
        report.items.extend(items);
    }

    apply_after_fault(fault, "push")?;
    maybe_pause("after_push", call_n);
    Ok(report)
}

fn run_push_chunk(
    repo: &Repo,
    remote: &str,
    ops: &[PushOp],
) -> std::result::Result<aigit_plugin_kit::git::Out, RemoteError> {
    let mut args: Vec<String> = vec!["push".into(), "--porcelain".into()];
    for op in ops {
        if let PushOp::ReplaceWithLease {
            remote_ref,
            expect_oid,
            ..
        } = op
        {
            let expect = expect_oid.as_deref().unwrap_or("");
            args.push(format!("--force-with-lease={remote_ref}:{expect}"));
        }
    }
    args.push(remote.into());
    for op in ops {
        match op {
            PushOp::FastForward { commit, remote_ref }
            | PushOp::ReplaceWithLease {
                commit, remote_ref, ..
            } => args.push(format!("{commit}:{remote_ref}")),
            PushOp::Delete { remote_ref } => args.push(format!(":{remote_ref}")),
        }
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    repo.run(&refs).map_err(|e| RemoteError::Other(e.message))
}

/// 解析 `git ls-remote` 输出。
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
        } else if let Some(machine) = refname.strip_prefix("refs/aigit/machines/")
            && !machine.is_empty()
            && !machine.contains('/')
        {
            out.machines.insert(machine.to_string(), oid.to_string());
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

/// 从 git 报错文字区分认证拒绝、离线、找不到远端引用与其它错误。
pub fn classify_remote_stderr(stderr: &str, action: &str) -> RemoteError {
    let trimmed = stderr.trim();
    let msg = if trimmed.is_empty() {
        format!("git {action} 失败")
    } else {
        trimmed.to_string()
    };
    let lower = trimmed.to_ascii_lowercase();

    // 先判权限/认证，避免 SSH "Permission denied" 同时带 "Could not read from remote repository" 被误判为离线。
    if lower.contains("permission denied")
        || lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
        || lower.contains("unauthorized")
        || lower.contains("access denied")
        || lower.contains("not authorized")
        || lower.contains("write access to repository not granted")
        || lower.contains("returned error: 401")
        || lower.contains("returned error: 403")
        || (lower.contains("remote: permission to ") && lower.contains("denied"))
    {
        return RemoteError::Auth(msg);
    }

    if lower.contains("couldn't find remote ref") || lower.contains("remote ref does not exist") {
        return RemoteError::RefRejected {
            remote_ref: String::new(),
            kind: RejectKind::Other,
            summary: "remote ref missing".into(),
            detail: msg,
        };
    }

    if lower.contains("could not resolve host")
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
        || lower.contains("does not appear to be a git repository")
        || lower.contains("not a git repository")
        || lower.contains("no such file or directory")
        || lower.contains("could not read from remote repository")
    {
        return RemoteError::Offline(msg);
    }

    RemoteError::Other(msg)
}

// ---------- 故障注入（全插件唯一一处读 AIGIT_TEST_PAUSE / AIGIT_TEST_ERRORPOINT）----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaultMode {
    None,
    Offline,
    Auth,
    LostReply,
    KillBefore,
    KillAfter,
}

fn check_errorpoint(action: &str, call_n: usize) -> FaultMode {
    let Ok(spec) = std::env::var("AIGIT_TEST_ERRORPOINT") else {
        return FaultMode::None;
    };
    parse_errorpoint(&spec, action, call_n)
}

fn parse_errorpoint(spec: &str, action: &str, call_n: usize) -> FaultMode {
    for part in spec.split(',') {
        let part = part.trim();
        let Some((lhs, rhs)) = part.split_once('=') else {
            continue;
        };
        let (act, nth) = match lhs.trim().split_once(':') {
            Some((a, n)) => (a.trim(), Some(n.trim())),
            None => (lhs.trim(), None),
        };
        if act != action {
            continue;
        }
        let matched = match nth {
            None => call_n == 1,
            Some("*") => true,
            Some(n) => n.parse::<usize>().ok() == Some(call_n),
        };
        if !matched {
            continue;
        }
        return match rhs.trim() {
            "offline" | "fail" => FaultMode::Offline,
            "auth" => FaultMode::Auth,
            "lost_reply" => FaultMode::LostReply,
            "kill_before" => FaultMode::KillBefore,
            "kill_after" => FaultMode::KillAfter,
            _ => FaultMode::None,
        };
    }
    FaultMode::None
}

fn apply_before_fault(mode: FaultMode, action: &str) -> std::result::Result<(), RemoteError> {
    match mode {
        FaultMode::Offline => Err(RemoteError::Offline(format!(
            "故障注入：{action} 失败（offline）"
        ))),
        FaultMode::Auth => Err(RemoteError::Auth(format!(
            "故障注入：{action} 被拒（auth）"
        ))),
        FaultMode::KillBefore => std::process::exit(86),
        FaultMode::None | FaultMode::LostReply | FaultMode::KillAfter => Ok(()),
    }
}

fn apply_after_fault(mode: FaultMode, action: &str) -> std::result::Result<(), RemoteError> {
    match mode {
        FaultMode::LostReply => Err(RemoteError::Offline(format!(
            "故障注入：{action} 已到达远端但回答丢失"
        ))),
        FaultMode::KillAfter => std::process::exit(86),
        FaultMode::None | FaultMode::Offline | FaultMode::Auth | FaultMode::KillBefore => Ok(()),
    }
}

/// 照内核 `AIGIT_TEST_PAUSE` 协议停在指定点：写 `<dir>/reached`，等 `<dir>/go` 出现并删掉。
/// 写法：`<point>[:<N>]=<dir>`，`<point>` 为 `before_ask`/`after_ask`/`before_fetch`/
/// `after_fetch`/`before_push`/`after_push`，`<N>` 省略时为 1，`*` 为每次。
fn maybe_pause(point: &str, call_n: usize) {
    let Ok(spec) = std::env::var("AIGIT_TEST_PAUSE") else {
        return;
    };
    let Some((lhs, dir)) = spec.split_once('=') else {
        return;
    };
    let (name, nth) = match lhs.trim().split_once(':') {
        Some((p, n)) => (p.trim(), Some(n.trim())),
        None => (lhs.trim(), None),
    };
    if name != point {
        return;
    }
    let matched = match nth {
        None => call_n == 1,
        Some("*") => true,
        Some(n) => n.parse::<usize>().ok() == Some(call_n),
    };
    if !matched {
        return;
    }
    let dir = Path::new(dir);
    let _ = std::fs::write(dir.join("reached"), "");
    let until = Instant::now() + Duration::from_secs(30);
    while std::fs::remove_file(dir.join("go")).is_err() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_errorpoint_rules() {
        assert_eq!(
            parse_errorpoint("push:2=lost_reply", "push", 1),
            FaultMode::None
        );
        assert_eq!(
            parse_errorpoint("push:2=lost_reply", "push", 2),
            FaultMode::LostReply
        );
        assert_eq!(
            parse_errorpoint("ask=offline,push:*=auth", "ask", 1),
            FaultMode::Offline
        );
        assert_eq!(
            parse_errorpoint("ask=offline,push:*=auth", "push", 5),
            FaultMode::Auth
        );
    }
}
