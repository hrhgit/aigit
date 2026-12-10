//! 一轮里的第 5 步（推）：把主干与本机改动合成一次推送、遵守 `pushInterval`、
//! 逐条处理主干/现状单/版本引用的结果，并在现状单租约冲突时即时拉回核对。

use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::own::{self, OwnPlan};
use crate::remote::{self, FetchSpec, PushItemStatus, PushOp, PushReport, RejectKind, RemoteError};
use crate::state::State;
use crate::{Error, MainInfo, Repo, Result, now};
use std::time::Instant;

/// 第 5 步推送的结果摘要。
#[derive(Debug, Default)]
pub struct Step5Outcome {
    pub pushed_main: bool,
    pub pushed_manifest: bool,
    pub pushed_versions: usize,
    pub deleted_refs: usize,
    pub deferred: bool,
}

/// 执行第 5 步推送。
#[allow(clippy::too_many_arguments)]
pub fn execute(
    repo: &Repo,
    cfg: &Config,
    remote_name: &str,
    main_info: &MainInfo,
    trunk_push: Option<PushOp>,
    own_plan: &OwnPlan,
    st: &mut State,
    respect_push_interval: bool,
    started_at: i64,
    started: Instant,
) -> Result<Step5Outcome> {
    if trunk_push.is_none() && !own_plan.has_push() {
        st.push_deferred = false;
        return Ok(Step5Outcome::default());
    }
    if should_defer(cfg, st, respect_push_interval, started_at) {
        st.push_deferred = true;
        return Ok(Step5Outcome {
            deferred: true,
            ..Step5Outcome::default()
        });
    }

    let (ops, had_main_push, new_manifest_oid) = build_push_batch(repo, trunk_push, own_plan)?;
    let report = match remote::push(repo, remote_name, &ops) {
        Ok(r) => r,
        Err(e) => return fail_remote(repo, st, started_at, started, e),
    };
    st.last_push_at = Some(now());
    st.push_deferred = false;

    let mut out = Step5Outcome::default();
    handle_main_result(
        repo,
        remote_name,
        main_info,
        had_main_push,
        &report,
        &mut out,
    );
    handle_manifest_result(
        repo,
        remote_name,
        main_info,
        new_manifest_oid.as_deref(),
        &report,
        st,
        started_at,
        started,
        &mut out,
    )?;
    handle_version_results(repo, own_plan, &report, st, started_at, started, &mut out)?;
    Ok(out)
}

fn should_defer(cfg: &Config, st: &State, respect: bool, started_at: i64) -> bool {
    if !respect || cfg.push_interval == 0 {
        return false;
    }
    st.last_push_at.is_some_and(|last| {
        started_at.saturating_sub(last) < i64::try_from(cfg.push_interval).unwrap_or(i64::MAX)
    })
}

fn build_push_batch(
    repo: &Repo,
    trunk_push: Option<PushOp>,
    own_plan: &OwnPlan,
) -> Result<(Vec<PushOp>, bool, Option<String>)> {
    let mut ops = Vec::new();
    let had_main = trunk_push.is_some();
    if let Some(op) = trunk_push {
        ops.push(op);
    }
    ops.extend(own_plan.version_ops.iter().cloned());
    let mut new_manifest_oid = None;
    if let Some(pending) = &own_plan.pending_manifest {
        let (oid, op) = own::commit_local_manifest(repo, pending)?;
        new_manifest_oid = Some(oid);
        ops.push(op);
    }
    Ok((ops, had_main, new_manifest_oid))
}

fn handle_main_result(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    had_main_push: bool,
    report: &PushReport,
    out: &mut Step5Outcome,
) {
    if !had_main_push {
        return;
    }
    let main_ref = remote::remote_main_ref(&main_info.branch);
    if let Some(status) = report.status_of(&main_ref)
        && status.is_ok()
    {
        out.pushed_main = true;
        let _ = repo.update_ref(
            &remote::local_shared_main_ref(remote_name, &main_info.branch),
            &main_info.main,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_manifest_result(
    repo: &Repo,
    remote_name: &str,
    main_info: &MainInfo,
    new_manifest_oid: Option<&str>,
    report: &PushReport,
    st: &mut State,
    started_at: i64,
    started: Instant,
    out: &mut Step5Outcome,
) -> Result<()> {
    let Some(oid) = new_manifest_oid else {
        return Ok(());
    };
    let own_ref = remote::machine_ref(&main_info.machine);
    let Some(status) = report.status_of(&own_ref) else {
        return Ok(());
    };
    match status {
        PushItemStatus::Ok => {
            out.pushed_manifest = true;
            let _ = repo.update_ref(
                &remote::local_remote_machine_ref(remote_name, &main_info.machine),
                oid,
            );
            Ok(())
        }
        PushItemStatus::Rejected {
            kind: RejectKind::StaleLease,
            ..
        } => handle_manifest_lease_conflict(
            repo,
            remote_name,
            &main_info.machine,
            st,
            started_at,
            started,
        ),
        PushItemStatus::Rejected {
            kind: RejectKind::RemoteRejected,
            summary,
        } => record_and_err(
            repo,
            st,
            started_at,
            started,
            "refs_refused",
            format!(
                "远端不收 refs/aigit/… 引用（{summary}）：换一个支持自定义引用的远端{}",
                stderr_hint(&report.stderr)
            ),
        ),
        PushItemStatus::Rejected { summary, .. } => record_and_err(
            repo,
            st,
            started_at,
            started,
            "remote",
            format!("推送现状单被拒：{summary}{}", stderr_hint(&report.stderr)),
        ),
    }
}

fn handle_version_results(
    repo: &Repo,
    own_plan: &OwnPlan,
    report: &PushReport,
    st: &mut State,
    started_at: i64,
    started: Instant,
    out: &mut Step5Outcome,
) -> Result<()> {
    for item in &report.items {
        if !item.remote_ref.starts_with("refs/aigit/v/") {
            continue;
        }
        if item.status.is_ok() {
            let is_delete = own_plan.version_ops.iter().any(
                |o| matches!(o, PushOp::Delete { remote_ref } if remote_ref == &item.remote_ref),
            );
            if is_delete {
                out.deleted_refs += 1;
            } else {
                out.pushed_versions += 1;
            }
        } else if let PushItemStatus::Rejected {
            kind: RejectKind::RemoteRejected,
            summary,
        } = &item.status
        {
            return record_and_err(
                repo,
                st,
                started_at,
                started,
                "refs_refused",
                format!(
                    "远端不收 {}（{summary}）：换一个支持自定义引用的远端{}",
                    item.remote_ref,
                    stderr_hint(&report.stderr)
                ),
            );
        }
    }
    Ok(())
}

fn handle_manifest_lease_conflict(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    st: &mut State,
    started_at: i64,
    started: Instant,
) -> Result<()> {
    let remote_ref = remote::machine_ref(self_machine);
    let local_copy = remote::local_remote_machine_ref(remote_name, self_machine);
    let _ = remote::fetch(
        repo,
        remote_name,
        &[FetchSpec {
            remote_ref,
            local_ref: local_copy.clone(),
        }],
    );
    let self_site = repo.site();
    if let Ok(Some((_, parsed))) = manifest::read_ref(repo, &local_copy) {
        match parsed {
            ParsedManifest::Forgotten(_) => {
                return record_and_err(
                    repo,
                    st,
                    started_at,
                    started,
                    "forgotten",
                    format!(
                        "本机已被注销，同步已停止：要接回来请重新运行 aigit multi install {remote_name}"
                    ),
                );
            }
            ParsedManifest::Active(m) if m.site != self_site => {
                return record_and_err(
                    repo,
                    st,
                    started_at,
                    started,
                    "duplicate_machine",
                    format!(
                        "另一个地方（{}）在用同一个机器号，同步已停止：如果是拷出来的，删掉 .git/aigit/ 重新 aigit init；如果是本机仓库搬了位置，运行 aigit multi install {remote_name} --moved",
                        m.site
                    ),
                );
            }
            _ => {}
        }
    }
    st.last_event = None;
    Ok(())
}

/// 记录远端通信错误并按分类返回。
pub fn fail_remote<T>(
    repo: &Repo,
    st: &mut State,
    started_at: i64,
    started: Instant,
    err: RemoteError,
) -> Result<T> {
    let ms = started.elapsed().as_millis() as u64;
    match &err {
        RemoteError::Offline(msg) => st.record_offline(started_at, ms, msg.clone()),
        RemoteError::Auth(msg) => st.record_error(started_at, ms, "auth", msg.clone()),
        RemoteError::RefRejected { detail, .. } => {
            st.record_error(started_at, ms, err.code(), detail.clone())
        }
        RemoteError::Other(msg) => st.record_error(started_at, ms, "remote", msg.clone()),
    }
    let _ = st.write(&repo.state_path());
    Err(err.into_error())
}

fn record_and_err<T>(
    repo: &Repo,
    st: &mut State,
    started_at: i64,
    started: Instant,
    code: &'static str,
    msg: String,
) -> Result<T> {
    let ms = started.elapsed().as_millis() as u64;
    st.record_error(started_at, ms, code, msg.clone());
    let _ = st.write(&repo.state_path());
    Err(Error::new(code, msg))
}

fn stderr_hint(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("remote:"))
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
