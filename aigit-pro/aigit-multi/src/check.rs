//! 可选的共享主干检查。`aigit-multi` 只向每台机器自己的候选分支发送待检查的确切提交。
//! 检查程序只读外部结论，同一对父提交和同一棵树沿用已经送检的合并提交。
use crate::remote::PushOp;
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
    Ok(
        repo.commit_parents(current)? == repo.commit_parents(previous)?
            && repo.tree_of(current)? == repo.tree_of(previous)?,
    )
}

/// 送检与推主干互斥。候选的等待状态要等 Git 确认该分支才记下。
pub(crate) enum HeadPush {
    Main(TrunkPush),
    Candidate(Check),
}

impl HeadPush {
    pub fn operation(&self, ctx: &RoundCtx<'_>) -> PushOp {
        match self {
            Self::Main(tp) => tp.to_push_op(),
            Self::Candidate(check) => PushOp::ReplaceWithLease {
                commit: check.commit.clone(),
                remote_ref: refs::remote_main_ref(&check.candidate),
                expect_oid: ctx.remote_refs.heads.get(&check.candidate).cloned(),
            },
        }
    }
}

/// 等待和失败都只挡主干，版本仍然参加这一轮原有的三步推送。
pub(crate) fn prepare(
    ctx: &RoundCtx<'_>,
    st: &mut State,
    mut push: Option<TrunkPush>,
) -> Result<Option<HeadPush>> {
    let (Some(provider), Some(tp)) = (&ctx.cfg.check, push.as_mut()) else {
        st.check = None;
        return Ok(push.map(HeadPush::Main));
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
    let publish = answer.decision == Decision::Publish;
    let decision = if publish {
        Decision::Pending
    } else {
        answer.decision
    };
    let since = st
        .check
        .as_ref()
        .filter(|c| c.commit == tp.commit && c.decision == decision)
        .map_or(ctx.started_at, |c| c.since);
    let check = Check {
        remote: ctx.remote_name.into(),
        provider: provider.clone(),
        candidate,
        commit: tp.commit.clone(),
        decision,
        detail: answer.detail,
        since,
    };
    if publish {
        return Ok(Some(HeadPush::Candidate(check)));
    }
    st.check = Some(check);
    Ok(push
        .filter(|_| decision == Decision::Passed)
        .map(HeadPush::Main))
}
