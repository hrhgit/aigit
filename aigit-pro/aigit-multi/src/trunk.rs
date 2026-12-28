//! 主干这一步：检查共有主干是否被改写、算两边关系、落后跟上、分叉合并或抢输让路。

use crate::manifest::Manifest;
use crate::refs;
use crate::remote::PushOp;
use crate::round::RoundCtx;
use crate::state::{LastRound, State};
use crate::trunk_segment::{self, ConflictResolution};
use crate::{CenterConn, Error, Repo, Result};
use serde_json::json;

/// 本机主干与共有主干的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Same,
    Ahead,
    Behind,
    Diverged,
    None,
}

impl Relation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Ahead => "ahead",
            Self::Behind => "behind",
            Self::Diverged => "diverged",
            Self::None => "none",
        }
    }

    pub const fn as_zh(self) -> &'static str {
        match self {
            Self::Same => "一样",
            Self::Ahead => "本机在前",
            Self::Behind => "本机在后",
            Self::Diverged => "分叉",
            Self::None => "远端暂无主干",
        }
    }

    pub fn from_str_name(s: &str) -> Option<Self> {
        match s {
            "same" => Some(Self::Same),
            "ahead" => Some(Self::Ahead),
            "behind" => Some(Self::Behind),
            "diverged" => Some(Self::Diverged),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    /// 把 JSON 里的关系名映射为中文标签（全包唯一映射，供 `status_render` 共用）。
    pub fn label_zh(s: &str) -> &str {
        match Self::from_str_name(s) {
            Some(r) => r.as_zh(),
            None => s,
        }
    }
}

/// 待在三步推送第 1 步推出的主干推送条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkPush {
    pub commit: String,
    pub remote_ref: String,
    /// 是否是本轮为分叉创建的合并提交（推成后需要 `advance` 本机主干）。
    pub is_merge: bool,
    /// 做合并时的本机主干提交号（传给 `advance` 的 `expect.main`）。
    pub expect_local_main: String,
}

impl TrunkPush {
    pub fn to_push_op(&self) -> PushOp {
        PushOp::FastForward {
            commit: self.commit.clone(),
            remote_ref: self.remote_ref.clone(),
        }
    }
}

/// 一轮里主干这一步（第 3 步）的准备结果。
#[derive(Debug, Clone)]
pub struct TrunkStep {
    /// 执行完本步后本机主干提交号（本机在后快进成功时会更新）。
    pub local_main: String,
    /// 本步结束时的两边关系。
    pub relation: Relation,
    /// 需要随第 5 步推出去的主干提交（领先或分叉合并提交）。
    pub push: Option<TrunkPush>,
    /// 本步结束后已确认的 `synced_shared`（未改写且已合上时会推进）。
    pub synced_shared: Option<String>,
    /// 本步停下时要挂出的主干警报 `(kind, text)`（`main_conflict` 或 `remote_rewritten`）。
    pub alarm: Option<(&'static str, String)>,
    /// 是否需要下一轮继续（如 `advance` 并发退回、刚排入或正在等让路退回）。
    pub needs_retry: bool,
    /// 本步是否把本机主干快进到了共有主干。
    pub advanced_main: bool,
    /// 本步是否排入了让路退回。
    pub yielded: bool,
}

/// Status and round use the same pair of trunk observations.
///
/// `shared_main` is the current shared ref while a round is idle. During a
/// running round, status may instead use the snapshot written by the previous
/// completed round so its fields remain self-consistent. `synced_shared`
/// follows one fallback order in both callers: the round snapshot, state,
/// local manifest, then merge-base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkSnapshot {
    pub shared_main: Option<String>,
    pub synced_shared: Option<String>,
}

pub struct TrunkSnapshotInput<'a> {
    pub remote_name: &'a str,
    pub local_main: &'a str,
    pub shared_main: Option<&'a str>,
    pub state: Option<&'a State>,
    pub self_manifest: Option<&'a Manifest>,
    pub last_round: Option<&'a LastRound>,
    pub round_busy: bool,
}

/// 调用 `advance`（`shared: true`）的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdvanceOutcome {
    /// 推进成功，返回推进后的本机主干提交号。
    Advanced(String),
    /// 推进前的插件尚未确认，或本机主干在这期间并发前进了，下一轮重来。
    Retry,
}

/// 算出本机主干和共有主干的关系。
pub fn relation(repo: &Repo, local_main: &str, shared_main: Option<&str>) -> Result<Relation> {
    let Some(shared) = shared_main else {
        return Ok(Relation::None);
    };
    if local_main == shared {
        return Ok(Relation::Same);
    }
    if repo.is_ancestor(shared, local_main)? {
        return Ok(Relation::Ahead);
    }
    if repo.is_ancestor(local_main, shared)? {
        return Ok(Relation::Behind);
    }
    Ok(Relation::Diverged)
}

/// 确定本机上次合上共有主干的提交号（全包唯一一处，供 `round` 与 `status` 共用）：
/// 1. `state.json` 里记下的；
/// 2. 丢了则从远端本机现状单抄本取；
/// 3. 也没有则回退到两边 `merge-base`（此时认不出强推改写）。
///
/// Resolve only the durable `synced_shared` fallback chain.
///
/// Prefer [`resolve_trunk_snapshot`] for callers that also need the shared
/// main snapshot. This narrower entry remains public for existing plugin
/// integrations.
pub fn resolve_synced_shared(
    repo: &Repo,
    remote_name: &str,
    state: Option<&State>,
    self_manifest: Option<&Manifest>,
    local_main: &str,
    shared_main: Option<&str>,
) -> Result<Option<String>> {
    if let Some(ss) = state.and_then(|s| s.synced_shared_for(remote_name)) {
        return Ok(Some(ss.to_string()));
    }
    if let Some(ss) = self_manifest.and_then(|m| m.synced_shared.as_deref()) {
        return Ok(Some(ss.to_string()));
    }
    if let Some(sm) = shared_main {
        return repo.merge_base(local_main, sm);
    }
    Ok(None)
}

/// Resolve the trunk snapshot used by both `round` and `status`.
pub fn resolve_trunk_snapshot(
    repo: &Repo,
    input: &TrunkSnapshotInput<'_>,
) -> Result<TrunkSnapshot> {
    if input.round_busy
        && let Some(last_round) = input
            .last_round
            .filter(|lr| lr.shared_main.is_some() || lr.synced_shared.is_some())
    {
        let synced_shared = last_round.synced_shared.clone().or_else(|| {
            input
                .state
                .and_then(|state| state.synced_shared_for(input.remote_name))
                .map(str::to_string)
        });
        return Ok(TrunkSnapshot {
            shared_main: last_round.shared_main.clone(),
            synced_shared,
        });
    }

    let synced_shared = resolve_synced_shared(
        repo,
        input.remote_name,
        input.state,
        input.self_manifest,
        input.local_main,
        input.shared_main,
    )?;
    Ok(TrunkSnapshot {
        shared_main: input.shared_main.map(str::to_string),
        synced_shared,
    })
}

/// 核对共有主干是否被强推改写（全包唯一实现，供 `prepare_step` 与 `status` 现算共用）：
/// 1. 存在 `shared_main` 与 `synced_shared`，且 `synced_shared` 不是 `shared_main` 的可达祖先；
/// 2. 或两边已判定为分叉且与本机主干没有共同历史（`merge-base` 不存在）。
pub fn check_remote_rewritten(
    repo: &Repo,
    local_main: &str,
    shared_main: Option<&str>,
    synced_shared: Option<&str>,
    rel: Option<Relation>,
) -> Result<Option<String>> {
    let Some(sm) = shared_main else {
        return Ok(None);
    };
    if let Some(ss) = synced_shared
        && !(ss == sm && (rel.is_some() || sm == local_main))
        && !repo.is_reachable_ancestor(ss, sm)?
    {
        return Ok(Some(format!(
            "共有主干被改写：上次合上的共有主干提交 {ss} 不在当前远端主干 {sm} 的历史里；主干同步已停下（处理办法还没定，先别动远端，叫负责人看）"
        )));
    }
    if rel == Some(Relation::Diverged) && !repo.merge_base_exists(local_main, sm)? {
        return Ok(Some(no_common_history_msg(local_main, sm)));
    }
    Ok(None)
}

fn no_common_history_msg(local_main: &str, shared_main: &str) -> String {
    format!(
        "共有主干与本机主干没有共同历史（本机 {local_main}，远端 {shared_main}）；主干同步已停下（处理办法还没定，先别动远端，叫负责人看）"
    )
}

/// 快进与分叉合并共用的本机推进入口。留待下一轮的推进保留原主干。
pub(crate) fn advance_shared(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    state: &mut State,
    commit: &str,
    expect_main: &str,
) -> Result<AdvanceOutcome> {
    if !crate::before_advance::prepare(ctx, state, expect_main, commit)? {
        return Ok(AdvanceOutcome::Retry);
    }
    let req = json!({
        "op": "advance",
        "commit": commit,
        "shared": true,
        "expect": {"main": expect_main},
    });
    match center.answer(&req)? {
        Ok(ans) => {
            if let Some(hooks) = &mut state.before_advance {
                hooks.advanced(ctx.started_at);
            }
            let new_main = ans["main"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(commit)
                .to_string();
            Ok(AdvanceOutcome::Advanced(new_main))
        }
        Err(r)
            if matches!(
                r.code.as_str(),
                "changed" | "not_fast_forward" | "main_moved"
            ) =>
        {
            Ok(AdvanceOutcome::Retry)
        }
        Err(r) => Err(Error::new(r.code, r.message)),
    }
}

/// 执行一轮里的主干步骤：改写核对 -> 落后快进 / 领先规划推 / 分叉算合并或抢输让路。
pub(crate) fn prepare_step(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: Option<&str>,
    state: &mut State,
    self_manifest: Option<&Manifest>,
) -> Result<TrunkStep> {
    let repo = ctx.repo;
    let main_info = ctx.main_info;
    let snapshot = resolve_trunk_snapshot(
        repo,
        &TrunkSnapshotInput {
            remote_name: ctx.remote_name,
            local_main: &main_info.main,
            shared_main,
            state: Some(state),
            self_manifest,
            last_round: None,
            round_busy: false,
        },
    )?;
    let known_synced = snapshot.synced_shared;

    // 1. 共有主干被改写核对：拉下来的共有主干必须是 synced_shared 的后代。
    if let Some(text) = check_remote_rewritten(
        repo,
        &main_info.main,
        shared_main,
        known_synced.as_deref(),
        None,
    )? {
        return rewritten_step(
            repo,
            &main_info.main,
            shared_main.expect("rewritten implies shared_main"),
            known_synced,
            text,
        );
    }

    let rel = relation(repo, &main_info.main, shared_main)?;
    match rel {
        Relation::Same => Ok(TrunkStep {
            local_main: main_info.main.clone(),
            relation: Relation::Same,
            push: None,
            synced_shared: shared_main.map(str::to_string).or(known_synced),
            alarm: None,
            needs_retry: false,
            advanced_main: false,
            yielded: false,
        }),
        Relation::None | Relation::Ahead => Ok(TrunkStep {
            local_main: main_info.main.clone(),
            relation: rel,
            push: Some(TrunkPush {
                commit: main_info.main.clone(),
                remote_ref: refs::remote_main_ref(&main_info.branch),
                is_merge: false,
                expect_local_main: main_info.main.clone(),
            }),
            synced_shared: known_synced,
            alarm: None,
            needs_retry: false,
            advanced_main: false,
            yielded: false,
        }),
        Relation::Behind => step_behind(
            ctx,
            center,
            state,
            shared_main.expect("Behind implies shared_main"),
            known_synced,
        ),
        Relation::Diverged => step_diverged(
            ctx,
            center,
            shared_main.expect("Diverged implies shared_main"),
            known_synced,
        ),
    }
}

fn rewritten_step(
    repo: &Repo,
    local_main: &str,
    shared_main: &str,
    synced_shared: Option<String>,
    text: String,
) -> Result<TrunkStep> {
    Ok(TrunkStep {
        local_main: local_main.to_string(),
        relation: relation(repo, local_main, Some(shared_main))?,
        push: None,
        synced_shared,
        alarm: Some(("remote_rewritten", text)),
        needs_retry: false,
        advanced_main: false,
        yielded: false,
    })
}

fn step_behind(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    state: &mut State,
    shared_main: &str,
    known_synced: Option<String>,
) -> Result<TrunkStep> {
    let local_main = &ctx.main_info.main;
    match advance_shared(ctx, center, state, shared_main, local_main)? {
        AdvanceOutcome::Advanced(new_main) => {
            let new_rel = relation(ctx.repo, &new_main, Some(shared_main))?;
            Ok(TrunkStep {
                local_main: new_main,
                relation: new_rel,
                push: None,
                synced_shared: Some(shared_main.to_string()),
                alarm: None,
                needs_retry: new_rel != Relation::Same,
                advanced_main: true,
                yielded: false,
            })
        }
        AdvanceOutcome::Retry => Ok(TrunkStep {
            local_main: local_main.to_string(),
            relation: Relation::Behind,
            push: None,
            synced_shared: known_synced,
            alarm: None,
            needs_retry: true,
            advanced_main: false,
            yielded: false,
        }),
    }
}

fn step_diverged(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: &str,
    known_synced: Option<String>,
) -> Result<TrunkStep> {
    let repo = ctx.repo;
    let main_info = ctx.main_info;
    let Some(base) = repo.merge_base(&main_info.main, shared_main)? else {
        return rewritten_step(
            repo,
            &main_info.main,
            shared_main,
            known_synced,
            no_common_history_msg(&main_info.main, shared_main),
        );
    };

    // 1. 用内核 merge 算内容：tree 本机主干、base merge-base、theirs 共有主干，不带 change。
    let ans = center.ask(&json!({
        "op": "merge",
        "tree": main_info.main,
        "base": base,
        "theirs": shared_main,
    }))?;
    let conflicts: Vec<String> = ans["conflicts"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // 2. 无冲突：创建合并提交（第一父共有主干，第二父本机主干），交由第 5 步先推后动本机。
    if conflicts.is_empty() {
        let tree = ans["tree"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("aigit", "内核 merge 回答缺少 tree"))?;
        let push = build_clean_merge_push(ctx, center, shared_main, &base, tree)?;
        return Ok(TrunkStep {
            local_main: main_info.main.clone(),
            relation: Relation::Diverged,
            push: Some(push),
            synced_shared: known_synced,
            alarm: None,
            needs_retry: false,
            advanced_main: false,
            yielded: false,
        });
    }

    // 3. 有冲突：抢输让路（先看整段 -> 检查排队 -> 退回最早冲突落地或 merge-base）。
    let res = trunk_segment::handle_conflict(repo, center, main_info, &base, &conflicts)?;
    Ok(conflict_resolution_to_step(
        res,
        &main_info.main,
        known_synced,
    ))
}

fn build_clean_merge_push(
    ctx: &RoundCtx<'_>,
    center: &mut CenterConn,
    shared_main: &str,
    base: &str,
    tree: &str,
) -> Result<TrunkPush> {
    let repo = ctx.repo;
    let main_info = ctx.main_info;
    let segment = trunk_segment::classify_local_segment(
        repo,
        center,
        &main_info.machine,
        &main_info.main,
        base,
        false,
    )?;
    let merge_commit = create_merge_commit(
        repo,
        tree,
        shared_main,
        &main_info.main,
        &ctx.machine_name,
        segment.live_own_landings_count(),
        segment.has_own_yield(),
    )?;
    Ok(TrunkPush {
        commit: merge_commit,
        remote_ref: refs::remote_main_ref(&main_info.branch),
        is_merge: true,
        expect_local_main: main_info.main.clone(),
    })
}

fn conflict_resolution_to_step(
    res: ConflictResolution,
    local_main: &str,
    known_synced: Option<String>,
) -> TrunkStep {
    let (alarm, needs_retry, yielded) = match res {
        ConflictResolution::MainConflict(text) => (Some(("main_conflict", text)), false, false),
        ConflictResolution::WaitingQueuedYield | ConflictResolution::RetryNextRound => {
            (None, true, false)
        }
        ConflictResolution::YieldEnqueued => (None, true, true),
    };
    TrunkStep {
        local_main: local_main.to_string(),
        relation: Relation::Diverged,
        push: None,
        synced_shared: known_synced,
        alarm,
        needs_retry,
        advanced_main: false,
        yielded,
    }
}

fn create_merge_commit(
    repo: &Repo,
    tree: &str,
    shared_main: &str,
    local_main: &str,
    machine_name: &str,
    landing_count: usize,
    has_own_yield: bool,
) -> Result<String> {
    let (author_name, author_email) = repo.local_ident()?;
    let msg = format_merge_commit_message(machine_name, landing_count, has_own_yield);
    let mut cmd = repo.command();
    cmd.args(["commit-tree", tree, "-p", shared_main, "-p", local_main])
        .env("GIT_AUTHOR_NAME", &author_name)
        .env("GIT_AUTHOR_EMAIL", &author_email)
        .env("GIT_COMMITTER_NAME", &author_name)
        .env("GIT_COMMITTER_EMAIL", &author_email);
    let out = aigit_plugin_kit::git::output(&mut cmd, Some(msg.as_bytes()))?
        .checked(|| "git commit-tree 创建合并提交".into())?;
    Ok(out.text())
}

/// 生成分叉合并提交的说明：有生效落地写落地数，仅带进让路退回时写“并入 <机器> 的让路退回”，绝不写“0 次落地”。
pub fn format_merge_commit_message(
    machine_name: &str,
    landing_count: usize,
    has_own_yield: bool,
) -> String {
    if landing_count > 0 {
        format!("并入 {machine_name} 的 {landing_count} 次落地\n")
    } else if has_own_yield {
        format!("并入 {machine_name} 的让路退回\n")
    } else {
        format!("并入 {machine_name} 的主干提交\n")
    }
}
