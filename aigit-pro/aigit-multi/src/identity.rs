//! 认本机名下那一份现状单：全包唯一一处判定与文案。
//!
//! 每轮开头、`StaleLease` 之后、`status` 现算警报，都走这里的同一个函数；文案不写插件名。

use crate::manifest::{self, Manifest, ParsedManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteError, SyncError};
use crate::{Repo, Result};
use std::time::Duration;

/// 本机名下远端现状单的五种状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelfManifestState {
    /// 远端上没有本机名下的现状单。
    Missing,
    /// 是本机自己的现状单（机器号和 `site` 都对）。
    Own(Box<Manifest>),
    /// 另一个地方在用同一个机器号（`site` 或 `machine` 不一致）。
    DuplicateMachine { other_site: String, since: i64 },
    /// 本机已被注销。
    Forgotten { seq: i64, since: i64 },
    /// 远端现状单格式不受支持。
    UnsupportedFormat { format: u32, since: i64 },
}

impl SelfManifestState {
    /// 阻塞同步时对应的 `(kind, text, since)`；文案不含插件名。
    pub fn alarm(&self, remote: &str) -> Option<(&'static str, String, i64)> {
        match self {
            Self::Missing | Self::Own(_) => None,
            Self::DuplicateMachine { other_site, since } => Some((
                "duplicate_machine",
                format!(
                    "另一个地方（{other_site}）在用同一个机器号，同步已停止：如果是拷出来的，删掉 .git/aigit/ 重新 aigit init；如果是本机仓库搬了位置，运行 aigit multi install {remote} --moved"
                ),
                *since,
            )),
            Self::Forgotten { since, .. } => Some((
                "forgotten",
                format!(
                    "本机已被注销，同步已停止：要接回来请重新运行 aigit multi install {remote}"
                ),
                *since,
            )),
            Self::UnsupportedFormat { format, since } => Some((
                "format",
                format!(
                    "远端本机现状单格式（第 {format} 版）不受支持：请各机一起升级并重新发布现状单"
                ),
                *since,
            )),
        }
    }
}

/// 唯一一处判定本机名下那份现状单的函数。
pub fn classify_self_manifest(
    parsed: Option<&ParsedManifest>,
    self_machine: &str,
    self_site: &str,
) -> SelfManifestState {
    match parsed {
        None => SelfManifestState::Missing,
        Some(ParsedManifest::UnsupportedFormat {
            format, written, ..
        }) => SelfManifestState::UnsupportedFormat {
            format: *format,
            since: *written,
        },
        Some(ParsedManifest::Forgotten(f)) => SelfManifestState::Forgotten {
            seq: f.seq,
            since: f.written,
        },
        Some(ParsedManifest::Active(m)) => {
            if m.machine != self_machine || m.site != self_site {
                SelfManifestState::DuplicateMachine {
                    other_site: m.site.clone(),
                    since: m.written,
                }
            } else {
                SelfManifestState::Own(m.clone())
            }
        }
    }
}

/// 同步完本机在远端那份现状单的结果。
#[derive(Debug, Clone)]
pub struct SelfSync {
    pub state: SelfManifestState,
    pub remote_oid: Option<String>,
    /// 手里见过（本机抄本与远端现状单两者取最大）的 `seq`，防止远端回拨后 `seq` 倒退。
    pub prev_seq: Option<i64>,
    /// 远端上的本机现状单 `seq` 比手里抄本更旧（被回拨过），需要写出更高 `seq` 覆盖。
    pub rolled_back: bool,
}

/// 本机现状单拉取规划（把 `copy_ref` 的读取结果交给 `finish_self_manifest` 复用，避免读两遍）。
#[derive(Debug, Clone)]
pub struct SelfFetchPlan {
    pub spec: Option<FetchSpec>,
    pub prev_copy_oid: Option<String>,
}

/// 规划是否需要从远端拉取本机名下的现状单（便于和主干、对端现状单合并成一次 `git fetch`）。
pub fn plan_self_fetch(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    remote_oid: Option<&str>,
) -> Result<SelfFetchPlan> {
    let copy_ref = refs::local_remote_machine_ref(remote_name, self_machine);
    let prev_copy_oid = repo.read_ref(&copy_ref)?;
    let Some(r_oid) = remote_oid else {
        return Ok(SelfFetchPlan {
            spec: None,
            prev_copy_oid,
        });
    };
    let need_fetch = prev_copy_oid.as_deref() != Some(r_oid) || !repo.has_commit(r_oid)?;
    let spec = need_fetch.then(|| FetchSpec {
        remote_ref: refs::machine_ref(self_machine),
        local_ref: refs::local_seen_machine_ref(remote_name, self_machine),
    });
    Ok(SelfFetchPlan {
        spec,
        prev_copy_oid,
    })
}

/// 在所需拉取完成后，本地解析并判定本机现状单状态（不发任何远端命令）。
pub fn finish_self_manifest(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    self_site: &str,
    remote_oid: Option<&str>,
    plan: SelfFetchPlan,
) -> std::result::Result<SelfSync, SyncError> {
    let copy_ref = refs::local_remote_machine_ref(remote_name, self_machine);
    let seen_ref = refs::local_seen_machine_ref(remote_name, self_machine);

    let prev_copy_oid = plan.prev_copy_oid;
    let prev_copy_parsed = match &prev_copy_oid {
        Some(oid) => Some(
            manifest::read_commit(repo, oid)
                .map_err(|e| SyncError::Remote(RemoteError::RemoteError(e.message)))?,
        ),
        None => None,
    };
    let prev_copy_seq = prev_copy_parsed.as_ref().and_then(ParsedManifest::seq);

    let Some(r_oid) = remote_oid else {
        // 远端上已没有本机名下的现状单：若是注销或重号则清掉抄本消警报；
        // 若是本机自己的旧抄本则先留着（推成了再替换），避免推前被杀丢掉 prev_copy_seq。
        repo.delete_ref(&seen_ref)?;
        if let Some(prev_parsed) = &prev_copy_parsed
            && !matches!(
                classify_self_manifest(Some(prev_parsed), self_machine, self_site),
                SelfManifestState::Own(_) | SelfManifestState::UnsupportedFormat { .. }
            )
        {
            repo.delete_ref(&copy_ref)?;
        }
        return Ok(SelfSync {
            state: SelfManifestState::Missing,
            remote_oid: None,
            prev_seq: prev_copy_seq,
            rolled_back: false,
        });
    };

    let parsed = manifest::read_commit(repo, r_oid)
        .map_err(|e| SyncError::Remote(RemoteError::RemoteError(e.message)))?;
    let state = classify_self_manifest(Some(&parsed), self_machine, self_site);
    let r_seq = parsed.seq();
    let prev_seq = match (prev_copy_seq, r_seq) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let rolled_back =
        matches!(&state, SelfManifestState::Own(m) if prev_copy_seq.is_some_and(|ps| m.seq < ps));

    // 非同位旧单回拨时，把抄本同步到远端最新（包括 forgotten / duplicate_machine / format 以便 status 现算）。
    if !rolled_back && prev_copy_oid.as_deref() != Some(r_oid) {
        repo.update_ref(&copy_ref, r_oid)?;
    }

    Ok(SelfSync {
        state,
        remote_oid: Some(r_oid.to_string()),
        prev_seq,
        rolled_back,
    })
}

/// 按 `ls-remote` 看到的本机远端 OID 拉取并判定本机现状单；拉不下来直接返 `SyncError`。
pub fn sync_self_manifest(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    self_site: &str,
    remote_oid: Option<&str>,
    timeout: Option<Duration>,
) -> std::result::Result<SelfSync, SyncError> {
    let plan = plan_self_fetch(repo, remote_name, self_machine, remote_oid)?;
    if let Some(spec) = &plan.spec {
        remote::fetch(repo, remote_name, std::slice::from_ref(spec), timeout)?;
    }
    finish_self_manifest(repo, remote_name, self_machine, self_site, remote_oid, plan)
}

/// 换本机现状单遇到 `StaleLease` 后：重新拉取远端那一份并交给同一个判定函数；
/// 拉不下来照实报 `SyncError`，不吞错。
pub fn refresh_self_after_stale_lease(
    repo: &Repo,
    remote_name: &str,
    self_machine: &str,
    self_site: &str,
    timeout: Option<Duration>,
) -> std::result::Result<SelfManifestState, SyncError> {
    let copy_ref = refs::local_remote_machine_ref(remote_name, self_machine);
    let seen_ref = refs::local_seen_machine_ref(remote_name, self_machine);
    match remote::fetch(
        repo,
        remote_name,
        &[FetchSpec {
            remote_ref: refs::machine_ref(self_machine),
            local_ref: seen_ref.clone(),
        }],
        timeout,
    ) {
        Ok(()) => {}
        Err(RemoteError::MissingRef(_)) => {
            repo.delete_ref(&seen_ref)?;
            repo.delete_ref(&copy_ref)?;
            return Ok(SelfManifestState::Missing);
        }
        Err(e) => return Err(SyncError::Remote(e)),
    }

    let Some(r_oid) = repo.read_ref(&seen_ref)? else {
        return Err(SyncError::Remote(RemoteError::RemoteError(
            "拉取远端本机现状单后本地引用缺失".to_string(),
        )));
    };
    let parsed = manifest::read_commit(repo, &r_oid)
        .map_err(|e| SyncError::Remote(RemoteError::RemoteError(e.message)))?;
    let state = classify_self_manifest(Some(&parsed), self_machine, self_site);
    repo.update_ref(&copy_ref, &r_oid)?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::ForgottenManifest;
    use std::collections::BTreeMap;

    fn mk_manifest(machine: &str, site: &str) -> Manifest {
        Manifest {
            format: aigit_multi_kit::MANIFEST_FORMAT,
            machine: machine.into(),
            name: "n".into(),
            site: site.into(),
            written: 100,
            seq: 10,
            branch: "main".into(),
            main: "0000".into(),
            synced_shared: None,
            merge_rules: "1111".into(),
            changes: BTreeMap::new(),
            landed: BTreeMap::new(),
            pins: Default::default(),
            drafts_paused: false,
            facts: BTreeMap::new(),
            parts: Default::default(),
        }
    }

    #[test]
    fn classifies_all_five_states_and_omits_plugin_name_in_alarm_text() {
        assert_eq!(
            classify_self_manifest(None, "m1", "h:/a"),
            SelfManifestState::Missing
        );

        let own = ParsedManifest::Active(Box::new(mk_manifest("m1", "h:/a")));
        assert!(matches!(
            classify_self_manifest(Some(&own), "m1", "h:/a"),
            SelfManifestState::Own(_)
        ));
        assert!(
            classify_self_manifest(Some(&own), "m1", "h:/a")
                .alarm("origin")
                .is_none()
        );

        let dup = classify_self_manifest(Some(&own), "m1", "h:/b");
        let (kind, text, _) = dup.alarm("origin").expect("dup alarm");
        assert_eq!(kind, "duplicate_machine");
        assert!(!text.contains("aigit-multi"));

        let f = ParsedManifest::Forgotten(ForgottenManifest::new("m1".into(), None, 200, 11));
        let fg = classify_self_manifest(Some(&f), "m1", "h:/a");
        let (kind, text, _) = fg.alarm("origin").expect("forgotten alarm");
        assert_eq!(kind, "forgotten");
        assert!(!text.contains("aigit-multi"));

        let u = ParsedManifest::UnsupportedFormat {
            format: 99,
            machine: Some("m1".into()),
            written: 300,
            seq: None,
        };
        let uf = classify_self_manifest(Some(&u), "m1", "h:/a");
        let (kind, text, _) = uf.alarm("origin").expect("format alarm");
        assert_eq!(kind, "format");
        assert!(!text.contains("aigit-multi"));
    }
}
