//! 一轮同步的选项与结果输出（JSON 与人类可读文字）。

use crate::config::Config;
use crate::manifest::{self, ParsedManifest};
use crate::refs;
use crate::remote::{RemoteError, RemoteRefs, SyncError};
use crate::state::{PeerError, RoundFingerprint, State};
use crate::trunk::Relation;
use crate::{Error, MainInfo, Repo, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// 一轮同步内各步骤共享的只读上下文（全轮只算一次机器显示名和 `site`）。
pub(crate) struct RoundCtx<'a> {
    pub repo: &'a Repo,
    pub programs: crate::Programs,
    pub cfg: &'a Config,
    pub remote_name: &'a str,
    pub main_info: &'a MainInfo,
    pub machine_name: String,
    pub self_site: String,
    pub remote_refs: &'a RemoteRefs,
    pub routes: BTreeMap<String, String>,
    pub fingerprint: RoundFingerprint,
    pub started_at: i64,
    pub started: Instant,
}

impl RoundCtx<'_> {
    pub(crate) fn timeout(&self) -> Option<Duration> {
        self.cfg.remote_timeout_duration()
    }

    pub(crate) fn fail_remote<T>(&self, st: &mut State, err: RemoteError) -> Result<T> {
        record_remote_error(
            self.repo,
            self.remote_name,
            st,
            self.started_at,
            self.started,
            err,
        )
    }

    pub(crate) fn fail_sync<T>(&self, st: &mut State, err: SyncError) -> Result<T> {
        match err {
            SyncError::Remote(e) => self.fail_remote(st, e),
            SyncError::Local(e) => Err(e),
        }
    }

    pub(crate) fn record_and_err<T>(
        &self,
        st: &mut State,
        code: &'static str,
        msg: String,
    ) -> Result<T> {
        let ms = self.started.elapsed().as_millis() as u64;
        st.record_error(self.remote_name, self.started_at, ms, code, msg.clone());
        let _ = st.write(&self.repo.state_path());
        Err(Error::new(code, msg))
    }
}

/// 一轮的运行选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct RoundOpts {
    pub notification: Option<crate::notify::Mode>,
    /// 是否遵守 `aigit-multi.pushInterval`（常驻循环开，手动 `--once` 和 `install` 关）。
    pub respect_push_interval: bool,
    /// 强制跳过开头指纹空转快路径。
    pub force_full: bool,
    /// 允许远端本机现状单是已注销时写出更大 `seq` 接回来（`install` 传 `true`）。
    pub allow_rejoin: bool,
    /// 允许远端本机现状单 `site` 不同时按新 `site` 覆盖（`install --moved` 传 `true`）。
    pub allow_moved: bool,
    /// 复用调用方刚拉入对象库的对端现状单（`install` 步骤 3 核对完分支后传 `true`，避免步骤 5 重复 `git fetch`）。
    pub reuse_fetched_peers: bool,
}

/// 一轮结束后的摘要（`aigit multi run --once --json` 的唯一输出形状）。
#[derive(Debug, Clone, Default)]
pub struct RoundOutcome {
    pub noop: bool,
    pub pushed_main: bool,
    pub advanced_main: bool,
    pub merged_main: bool,
    pub yielded: bool,
    pub pushed_manifest: bool,
    pub pushed_versions: usize,
    pub deleted_refs: usize,
    pub push_deferred: bool,
    pub needs_retry: bool,
    pub check: Option<crate::check::Check>,
    pub trunk_relation: Option<Relation>,
    pub remote_machines: usize,
    pub active_machines: usize,
    pub forgotten_machines: usize,
    pub received: usize,
    pub closed: usize,
    pub waiting: usize,
    pub swept_refs: usize,
    pub peer_errors: Vec<PeerError>,
    pub ms: u64,
    /// 本轮开头读到的本机事件序号（供常驻循环推进游标，不吞并发事件）。
    pub start_event: i64,
    /// 本轮是否真正尝试了推送（供常驻循环同步试推时间）。
    pub attempted_push: bool,
}

impl RoundOutcome {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": true,
            "noop": self.noop,
            "pushed_main": self.pushed_main,
            "advanced_main": self.advanced_main,
            "merged_main": self.merged_main,
            "yielded": self.yielded,
            "pushed_manifest": self.pushed_manifest,
            "pushed_versions": self.pushed_versions,
            "deleted_refs": self.deleted_refs,
            "push_deferred": self.push_deferred,
            "check":self.check,
            "trunk_relation": self.trunk_relation.map(Relation::as_str),
            "remote_machines": self.remote_machines,
            "active_machines": self.active_machines,
            "forgotten_machines": self.forgotten_machines,
            "received": self.received,
            "closed": self.closed,
            "waiting": self.waiting,
            "swept_refs": self.swept_refs,
            "peer_errors": self.peer_errors,
            "ms": self.ms,
        })
    }

    pub fn render_text(&self) -> String {
        if self.noop {
            format!("aigit-multi：没有变化（{} ms）", self.ms)
        } else {
            let mut text = format!(
                "aigit-multi：完成一轮（{} ms；推主干={}、跟主干={}、并主干={}、让路={}、推现状单={}、推版本={}、删引用={}、收={}、关={}、等主干={}、清扫={}）",
                self.ms,
                if self.pushed_main { "是" } else { "否" },
                if self.advanced_main { "是" } else { "否" },
                if self.merged_main { "是" } else { "否" },
                if self.yielded { "是" } else { "否" },
                if self.pushed_manifest { "是" } else { "否" },
                self.pushed_versions,
                self.deleted_refs,
                self.received,
                self.closed,
                self.waiting,
                self.swept_refs,
            );
            for error in &self.peer_errors {
                text.push('\n');
                text.push_str(&error.text);
            }
            text
        }
    }
}

/// 统计远端当前在场（`seen`）机器里的 `(活跃台数含本机, 已注销台数)`，与 `status` 口径完全一致。
pub(crate) fn count_remote_machines(
    repo: &Repo,
    remote_name: &str,
    versions: bool,
    parsed_cache: &BTreeMap<String, ParsedManifest>,
) -> Result<(usize, usize)> {
    if !versions {
        return Ok((0, 0));
    }
    let seen_prefix = refs::local_seen_machines_prefix(remote_name);
    let acc_prefix = refs::local_remote_machines_prefix(remote_name);
    let raw = repo.list_refs_many(&[&seen_prefix, &acc_prefix])?;

    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut accepted: Vec<(String, String)> = Vec::new();
    for (refname, oid) in raw {
        if let Some(mid) = refs::parse_prefixed_machine(&seen_prefix, &refname) {
            seen.insert(mid.to_string());
        } else if let Some(mid) = refs::parse_prefixed_machine(&acc_prefix, &refname) {
            accepted.push((mid.to_string(), oid));
        }
    }

    let present_oids: Vec<String> = accepted
        .into_iter()
        .filter(|(mid, _)| seen.contains(mid))
        .map(|(_, oid)| oid)
        .collect();
    let uncached: Vec<String> = present_oids
        .iter()
        .filter(|oid| !parsed_cache.contains_key(*oid))
        .cloned()
        .collect();
    let freshly_read = manifest::read_commits_map(repo, &uncached)?;

    let mut active = 0usize;
    let mut forgotten = 0usize;
    for oid in &present_oids {
        let parsed = parsed_cache
            .get(oid)
            .or_else(|| freshly_read.get(oid).and_then(|r| r.as_ref().ok()));
        match parsed {
            Some(ParsedManifest::Forgotten(_)) => forgotten += 1,
            Some(_) => active += 1,
            None => {}
        }
    }
    Ok((active, forgotten))
}

/// 记录远端通信错误并按分类返回（优先把原远端错误返给调用方，写盘失败不掩盖真实错误）。
pub(crate) fn record_remote_error<T>(
    repo: &Repo,
    remote_name: &str,
    st: &mut State,
    started_at: i64,
    started: Instant,
    err: RemoteError,
) -> Result<T> {
    let ms = started.elapsed().as_millis() as u64;
    match &err {
        RemoteError::Offline(msg) => st.record_offline(remote_name, started_at, ms, msg.clone()),
        RemoteError::Timeout(msg) => {
            st.record_unreachable(remote_name, started_at, ms, "timeout", msg.clone())
        }
        _ => st.record_error(
            remote_name,
            started_at,
            ms,
            err.code(),
            err.message().to_string(),
        ),
    }
    let _ = st.write(&repo.state_path());
    Err(err.into_error())
}
