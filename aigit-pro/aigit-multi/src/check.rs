//! 可选的共享主干检查。`aigit-multi` 只向每台机器自己的候选分支发送待检查的确切提交。
//! 检查程序只读外部结论，同一对父提交和同一棵树沿用已经送检的合并提交。
use crate::remote::{self, PushItemStatus, PushOp};
use crate::round::RoundCtx;
use crate::state::State;
use crate::trunk::TrunkPush;
use crate::{Repo, Result, err, facts, refs};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Publish,
    Pending,
    Passed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub remote: String,
    pub provider: String,
    pub candidate: String,
    pub commit: String,
    pub decision: Decision,
    pub detail: String,
    pub since: i64,
}

impl Check {
    pub fn waiting(&self) -> bool {
        self.decision != Decision::Passed
    }
}

#[derive(Deserialize)]
struct Reply {
    commit: String,
    decision: Decision,
    #[serde(default)]
    detail: String,
}

const CANDIDATE_PREFIX: &str = "aigit-check/";

pub(crate) fn branch(machine: &str) -> String {
    format!("{CANDIDATE_PREFIX}{machine}")
}

pub(crate) fn is_candidate(name: &str) -> bool {
    name.strip_prefix(CANDIDATE_PREFIX)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn require_sheets(enabled: bool) -> Result<()> {
    if !enabled {
        return err(
            "config",
            "推前检查需要独立候选分支，不能与 --main-only 一起使用。请先核对 aigit-multi.check 的配置",
        );
    }
    Ok(())
}

fn same_merge(repo: &Repo, current: &str, previous: &str) -> Result<bool> {
    if !repo.has_commit(previous)? {
        return Ok(false);
    }
    let spec = |commit: &str| format!("{commit}^{{tree}}");
    Ok(
        repo.commit_parents(current)? == repo.commit_parents(previous)?
            && repo.ok(&["rev-parse", &spec(current)])?
                == repo.ok(&["rev-parse", &spec(previous)])?,
    )
}

/// 等待和失败都只挡主干，版本仍然参加这一轮原有的三步推送。
pub(crate) fn prepare(
    ctx: &RoundCtx<'_>,
    st: &mut State,
    push: &mut Option<TrunkPush>,
) -> Result<()> {
    let (Some(provider), Some(tp)) = (&ctx.cfg.check, push.as_mut()) else {
        st.check = None;
        return Ok(());
    };
    require_sheets(ctx.cfg.versions)?;
    let candidate = branch(&ctx.main_info.machine);
    let previous = ctx.remote_refs.heads.get(&candidate);
    if tp.is_merge
        && let Some(commit) = previous
        && same_merge(ctx.repo, &tp.commit, commit)?
    {
        tp.commit = commit.clone();
    }
    let published = previous == Some(&tp.commit);
    let request = json!({
        "protocol":1,"op":"check","machine":ctx.main_info.machine,
        "remote":ctx.remote_name,"branch":ctx.main_info.branch,"commit":tp.commit,
        "candidate":candidate,"published":published,
    });
    let answer: Reply =
        serde_json::from_value(facts::invoke(ctx, provider, &request)?).map_err(|e| {
            crate::Error::new("protocol", format!("检查程序 {provider} 的结论无效：{e}"))
        })?;
    if answer.commit != tp.commit || (answer.decision == Decision::Publish) == published {
        return err(
            "protocol",
            format!("检查程序 {provider} 的答复与本次送检提交或阶段不符"),
        );
    }
    let mut decision = answer.decision;
    if decision == Decision::Publish {
        let reference = refs::remote_main_ref(&candidate);
        let op = PushOp::ReplaceWithLease {
            commit: tp.commit.clone(),
            remote_ref: reference.clone(),
            expect_oid: previous.cloned(),
        };
        st.last_push_attempt_at = Some(crate::now());
        let report = match remote::push(ctx.repo, ctx.remote_name, &[op], true, ctx.timeout()) {
            Ok(report) => report,
            Err(e) => return ctx.fail_remote(st, e),
        };
        match report.status_of(&reference) {
            Some(PushItemStatus::Ok) => decision = Decision::Pending,
            Some(PushItemStatus::Rejected { kind, summary }) => {
                return ctx.fail_remote(
                    st,
                    remote::map_push_rejection(&reference, *kind, summary, &report.stderr),
                );
            }
            None => {
                return ctx.record_and_err(
                    st,
                    "remote_error",
                    format!("远端缺少候选分支 {reference} 的回执"),
                );
            }
        }
    }
    let since = st
        .check
        .as_ref()
        .filter(|c| c.commit == tp.commit && c.decision == decision)
        .map_or(ctx.started_at, |c| c.since);
    st.check = Some(Check {
        remote: ctx.remote_name.into(),
        provider: provider.clone(),
        candidate,
        commit: tp.commit.clone(),
        decision,
        detail: answer.detail,
        since,
    });
    if decision != Decision::Passed {
        *push = None;
    }
    Ok(())
}
