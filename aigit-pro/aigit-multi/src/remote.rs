//! 和远端来往的一层：整个插件里只有这一个文件起 `git ls-remote`、`git fetch`、`git push`。
//!
//! 所有远端命令一律固定 `LC_ALL=C`、`LANG=C` 并移除 `LANGUAGE`，避免本地化译文破坏错误分类。
//! 故障注入与暂停（`remote_fault`）按每次实际 git 子进程调用计数，覆盖分批之间与步骤之间。

pub use crate::refs::{
    local_remote_machine_ref, local_remote_machines_prefix, local_remote_version_ref,
    local_remote_versions_prefix, local_shared_main_ref, machine_ref, parse_remote_version_ref,
    parse_version_ref, remote_main_ref, version_ref,
};
pub use crate::remote_parse::{
    FetchSpec, PushItemResult, PushItemStatus, PushOp, PushReport, RejectKind, RemoteError,
    RemoteRefs, SyncError, classify_remote_stderr, map_push_rejection, parse_ls_remote,
    parse_push_porcelain, parse_version_ls_remote,
};

use crate::Repo;
use crate::refs::{REMOTE_HEADS_GLOB, REMOTE_MACHINES_GLOB, REMOTE_VERSIONS_GLOB};
use crate::remote_fault::{apply_after_fault, apply_before_fault, check_errorpoint, maybe_pause};
use crate::remote_parse::classify_remote_error;
use aigit_plugin_kit::git::Out;
use aigit_plugin_kit::platform::{self, TimedOutput};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static ASK_COUNT: AtomicUsize = AtomicUsize::new(0);
static LIST_VER_COUNT: AtomicUsize = AtomicUsize::new(0);
static FETCH_COUNT: AtomicUsize = AtomicUsize::new(0);
static PUSH_COUNT: AtomicUsize = AtomicUsize::new(0);

/// 单次 `git fetch`/`git push` 携带的引用上限，避免 Windows 32 KiB 命令行限制。
pub const REFSPEC_CHUNK: usize = 150;

fn run_remote_git(
    repo: &Repo,
    remote: &str,
    label: &str,
    args: &[&str],
    timeout: Option<Duration>,
) -> std::result::Result<Out, RemoteError> {
    let mut cmd = repo.command();
    // 主连接由同步程序单独持有。短命令的进程组即使超时也只会带走借用方。
    if args.first() == Some(&"push")
        && let Some(path) = repo.deliveries.get(remote).and_then(|d| d.socket.as_ref())
    {
        cmd.env(
            "GIT_SSH_COMMAND",
            format!("ssh -o ControlMaster=no -S {}", path.display()),
        );
    }
    cmd.env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("LANGUAGE")
        .args(args);
    match platform::run_with_timeout(&mut cmd, None, timeout) {
        Ok(TimedOutput::Completed(out)) => Ok(Out::from_output(out)),
        Ok(TimedOutput::TimedOut { elapsed }) => {
            let limit_secs = timeout.map_or(0, |d| d.as_secs());
            let waited_secs = elapsed.as_secs().max(limit_secs);
            Err(RemoteError::Timeout(format!(
                "远端命令 `{label}` 超时（已等 {waited_secs} 秒，上限 {limit_secs} 秒），已终止进程树"
            )))
        }
        Err(e) => Err(RemoteError::RemoteError(format!("无法启动 git：{e}"))),
    }
}

/// 动作 1（问）：常规轮只问 `refs/heads/<branch>` 与 `refs/aigit/machines/*`，不列版本引用。
pub fn ask(
    repo: &Repo,
    remote: &str,
    branch: &str,
    timeout: Option<Duration>,
) -> std::result::Result<RemoteRefs, RemoteError> {
    ask_inner(repo, remote, branch, false, None, timeout)
}

/// `install` 专用问远端：一次 `ls-remote` 同时拿回全部 `refs/heads/*` 与 `refs/aigit/machines/*`，
/// 供主分支一致性核对使用。
pub fn ask_for_install(
    repo: &Repo,
    remote: &str,
    branch: &str,
    timeout: Option<Duration>,
) -> std::result::Result<RemoteRefs, RemoteError> {
    ask_inner(repo, remote, branch, true, None, timeout)
}

pub(crate) fn ask_with_candidate(
    repo: &Repo,
    remote: &str,
    branch: &str,
    machine: &str,
    timeout: Option<Duration>,
) -> std::result::Result<RemoteRefs, RemoteError> {
    let candidate = remote_main_ref(&crate::check::branch(machine));
    ask_inner(repo, remote, branch, false, Some(&candidate), timeout)
}

fn ask_inner(
    repo: &Repo,
    remote: &str,
    branch: &str,
    all_heads: bool,
    candidate: Option<&str>,
    timeout: Option<Duration>,
) -> std::result::Result<RemoteRefs, RemoteError> {
    if !all_heads && let Some(refs) = repo.deliveries.get(remote).and_then(|d| d.refs.as_ref()) {
        return Ok(refs.clone());
    }
    let call_n = ASK_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    maybe_pause("before_ask", call_n);
    let fault = check_errorpoint("ask", call_n);
    apply_before_fault(fault, "ask")?;

    let main_ref = remote_main_ref(branch);
    let heads_pattern = if all_heads {
        REMOTE_HEADS_GLOB
    } else {
        main_ref.as_str()
    };
    let label = format!("git ls-remote {remote}");
    let mut args = vec!["ls-remote", remote, heads_pattern, REMOTE_MACHINES_GLOB];
    args.extend(candidate);
    let out = run_remote_git(repo, remote, &label, &args, timeout)?;

    apply_after_fault(fault, "ask")?;
    maybe_pause("after_ask", call_n);

    if out.code != 0 {
        return Err(classify_remote_error(
            repo,
            remote,
            &out.stderr,
            "ls-remote",
        ));
    }
    Ok(parse_ls_remote(&out.text(), &main_ref))
}

/// 仅把远端引用对应的对象拉入本机对象库，不写任何本机引用或 `FETCH_HEAD`（供 `install` 预检对端现状单）。
pub fn fetch_objects(
    repo: &Repo,
    remote: &str,
    remote_refs: &[String],
    timeout: Option<Duration>,
) -> std::result::Result<(), RemoteError> {
    if remote_refs.is_empty() {
        return Ok(());
    }
    let label = format!("git fetch {remote}");
    for chunk in remote_refs.chunks(REFSPEC_CHUNK) {
        let mut args: Vec<&str> = vec![
            "fetch",
            "--no-write-fetch-head",
            "--no-tags",
            "--no-recurse-submodules",
            "--quiet",
            remote,
        ];
        for r in chunk {
            args.push(r.as_str());
        }
        let out = run_remote_git(repo, remote, &label, &args, timeout)?;
        if out.code != 0 {
            return Err(classify_remote_error(repo, remote, &out.stderr, "fetch"));
        }
    }
    Ok(())
}

/// 一轮内按已问到的确切提交取对象。禁止 Git 顺手更新远端跟踪分支，
/// 否则问过以后远端走了一步，写入的跟踪位置和本轮采用的提交就会不同。
pub(crate) fn fetch_round(
    repo: &Repo,
    remote: &str,
    ids: &[String],
    timeout: Option<Duration>,
) -> std::result::Result<(), RemoteError> {
    for chunk in ids.chunks(REFSPEC_CHUNK) {
        let call_n = FETCH_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
        maybe_pause("before_fetch", call_n);
        let fault = check_errorpoint("fetch", call_n);
        apply_before_fault(fault, "fetch")?;
        let mut args = vec![
            "fetch",
            "--no-write-fetch-head",
            "--refmap=",
            "--no-tags",
            "--no-recurse-submodules",
            "--quiet",
            remote,
        ];
        args.extend(chunk.iter().map(String::as_str));
        let out = run_remote_git(repo, remote, &format!("git fetch {remote}"), &args, timeout)?;
        apply_after_fault(fault, "fetch")?;
        maybe_pause("after_fetch", call_n);
        if out.code != 0 {
            return Err(classify_remote_error(repo, remote, &out.stderr, "fetch"));
        }
    }
    Ok(())
}

/// 批量拉取对象，遇 `MissingRef` 时退回逐条跳过已消失的远端引用（不掩盖离线/认证/超时错误）。
pub fn fetch_objects_resilient(
    repo: &Repo,
    remote: &str,
    remote_refs: &[String],
    timeout: Option<Duration>,
) -> std::result::Result<(), RemoteError> {
    resilient_missing_ref(remote_refs, |batch| {
        fetch_objects(repo, remote, batch, timeout)
    })
}

/// 批量拉取引用，遇 `MissingRef` 时退回逐条跳过已消失的远端引用（不掩盖离线/认证/超时错误）。
pub fn fetch_resilient(
    repo: &Repo,
    remote: &str,
    specs: &[FetchSpec],
    timeout: Option<Duration>,
) -> std::result::Result<(), RemoteError> {
    resilient_missing_ref(specs, |batch| fetch(repo, remote, batch, timeout))
}

fn resilient_missing_ref<T, F>(
    items: &[T],
    mut run_batch: F,
) -> std::result::Result<(), RemoteError>
where
    F: FnMut(&[T]) -> std::result::Result<(), RemoteError>,
{
    if items.is_empty() {
        return Ok(());
    }
    match run_batch(items) {
        Ok(()) => Ok(()),
        Err(RemoteError::MissingRef(_)) => {
            if items.len() <= 1 {
                return Ok(());
            }
            for item in items {
                match run_batch(std::slice::from_ref(item)) {
                    Ok(()) | Err(RemoteError::MissingRef(_)) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// 批量删除远端引用并统计 `(成功删掉条数, 失败条数)`（`round_push`、`forget`、`sweep` 共用）。
pub fn delete_refs(
    repo: &Repo,
    remote: &str,
    remote_refs: &[String],
    timeout: Option<Duration>,
) -> std::result::Result<(usize, usize), RemoteError> {
    if remote_refs.is_empty() {
        return Ok((0, 0));
    }
    let ops: Vec<PushOp> = remote_refs
        .iter()
        .map(|r| PushOp::Delete {
            remote_ref: r.clone(),
        })
        .collect();
    let report = push(repo, remote, &ops, false, timeout)?;
    let statuses = report.by_ref();
    let mut deleted = 0usize;
    let mut failed = 0usize;
    for r in remote_refs {
        if statuses.get(r.as_str()).is_some_and(|s| s.is_ok()) {
            deleted += 1;
        } else {
            failed += 1;
        }
    }
    Ok((deleted, failed))
}

/// 清扫专用：列出远端全部 `refs/aigit/v/*` 引用名。
pub fn list_version_refs(
    repo: &Repo,
    remote: &str,
    timeout: Option<Duration>,
) -> std::result::Result<Vec<String>, RemoteError> {
    if let Some(names) = repo.deliveries.get(remote).and_then(|d| d.drafts.as_ref()) {
        return Ok(names.clone());
    }
    let call_n = LIST_VER_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    maybe_pause("before_list_versions", call_n);
    let fault = check_errorpoint("list_versions", call_n);
    apply_before_fault(fault, "list_versions")?;

    let label = format!("git ls-remote {remote} {REMOTE_VERSIONS_GLOB}");
    let out = run_remote_git(
        repo,
        remote,
        &label,
        &["ls-remote", remote, REMOTE_VERSIONS_GLOB],
        timeout,
    )?;

    apply_after_fault(fault, "list_versions")?;
    maybe_pause("after_list_versions", call_n);

    if out.code != 0 {
        return Err(classify_remote_error(
            repo,
            remote,
            &out.stderr,
            "ls-remote",
        ));
    }
    Ok(parse_version_ls_remote(&out.text()))
}

/// 动作 2（拉）：给一串 `(远端引用, 本机引用)`，按 `REFSPEC_CHUNK` 分批执行 `git fetch --no-tags`。
pub fn fetch(
    repo: &Repo,
    remote: &str,
    specs: &[FetchSpec],
    timeout: Option<Duration>,
) -> std::result::Result<(), RemoteError> {
    if specs.is_empty() {
        return Ok(());
    }
    let label = format!("git fetch {remote}");
    for chunk in specs.chunks(REFSPEC_CHUNK) {
        let call_n = FETCH_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
        maybe_pause("before_fetch", call_n);
        let fault = check_errorpoint("fetch", call_n);
        apply_before_fault(fault, "fetch")?;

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
        let out = run_remote_git(repo, remote, &label, &refs, timeout)?;

        apply_after_fault(fault, "fetch")?;
        maybe_pause("after_fetch", call_n);

        if out.code != 0 {
            return Err(classify_remote_error(repo, remote, &out.stderr, "fetch"));
        }
    }
    Ok(())
}

/// 动作 3（推）：按 `REFSPEC_CHUNK` 分批执行 `git push --porcelain`，逐条返回结果。
/// `stop_on_reject` 为 `true` 时，批内若出现除主干非快进之外的拒绝即停止后续批次。
pub fn push(
    repo: &Repo,
    remote: &str,
    ops: &[PushOp],
    stop_on_reject: bool,
    timeout: Option<Duration>,
) -> std::result::Result<PushReport, RemoteError> {
    let mut report = PushReport::default();
    for chunk in ops.chunks(REFSPEC_CHUNK) {
        let call_n = PUSH_COUNT.fetch_add(1, Ordering::SeqCst) + 1;
        maybe_pause("before_push", call_n);
        let fault = check_errorpoint("push", call_n);
        apply_before_fault(fault, "push")?;

        let out = run_push_chunk(repo, remote, chunk, timeout)?;

        apply_after_fault(fault, "push")?;
        maybe_pause("after_push", call_n);

        if out.code != 0
            && let Some(e) = crate::remote_parse::server_error(&out.stderr)
        {
            return Err(e);
        }
        let items = parse_push_porcelain(&String::from_utf8_lossy(&out.stdout));
        if !out.stderr.is_empty() {
            if !report.stderr.is_empty() {
                report.stderr.push('\n');
            }
            report.stderr.push_str(out.stderr.trim());
        }
        if items.is_empty() && out.code != 0 {
            return Err(classify_remote_error(repo, remote, &out.stderr, "push"));
        }
        // 候选也是 heads 下的引用，但它按指定旧值写，拒绝时不能当作主干抢输。
        let main = chunk.iter().find_map(|op| match op {
            PushOp::FastForward { remote_ref, .. } if remote_ref.starts_with("refs/heads/") => {
                Some(remote_ref)
            }
            _ => None,
        });
        let chunk_fatal_reject = stop_on_reject
            && items.iter().any(|i| match &i.status {
                PushItemStatus::Ok => false,
                PushItemStatus::Rejected {
                    kind: RejectKind::NonFastForward,
                    ..
                } if main == Some(&i.remote_ref) => false,
                PushItemStatus::Rejected { .. } => true,
            });
        report.items.extend(items);
        if chunk_fatal_reject {
            break;
        }
    }
    Ok(report)
}

fn run_push_chunk(
    repo: &Repo,
    remote: &str,
    ops: &[PushOp],
    timeout: Option<Duration>,
) -> std::result::Result<Out, RemoteError> {
    let mut args: Vec<String> = vec!["push".into(), "--porcelain".into()];
    let mut has_lease = false;
    for op in ops {
        if let PushOp::ReplaceWithLease {
            remote_ref,
            expect_oid,
            ..
        } = op
        {
            has_lease = true;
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
    let label = if has_lease {
        format!("git push --force-with-lease {remote}")
    } else {
        format!("git push {remote}")
    };
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_remote_git(repo, remote, &label, &refs, timeout)
}
