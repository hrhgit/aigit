//! 认本机名下那一份现状单：全包唯一一处判定与文案。
//!
//! 每轮开头、`StaleLease` 之后、`status` 现算警报，都走这里的同一个函数；文案不写插件名。

use crate::Repo;
use crate::manifest::{self, Manifest, ParsedManifest};
use crate::refs;
use crate::remote::{self, FetchSpec, RemoteError, SyncError};
use crate::sources::Sheets;
use crate::tracking::Updates;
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

/// 本机回执与其他现状单共用读取结果，但继续按本机机器号、地点和最大序号判定。
pub(crate) fn accept_self_manifest(
    remote_name: &str,
    self_machine: &str,
    self_site: &str,
    remote_oid: Option<&str>,
    prev_copy_oid: Option<&str>,
    sheets: &Sheets,
    updates: &mut Updates,
) -> std::result::Result<SelfSync, SyncError> {
    let copy_ref = refs::local_remote_machine_ref(remote_name, self_machine);
    let read = |oid: &str| {
        sheets[oid]
            .as_ref()
            .map_err(|e| SyncError::Remote(RemoteError::RemoteError(e.message.clone())))
    };
    let prev_copy_parsed = prev_copy_oid.map(read).transpose()?;
    let prev_copy_seq = prev_copy_parsed.and_then(ParsedManifest::seq);

    let Some(r_oid) = remote_oid else {
        // 远端上已没有本机名下的现状单：若是注销或重号则清掉抄本消警报；
        // 若是本机自己的旧抄本则先留着（推成了再替换），避免推前被杀丢掉 prev_copy_seq。
        if let Some(prev_parsed) = prev_copy_parsed
            && !matches!(
                classify_self_manifest(Some(prev_parsed), self_machine, self_site),
                SelfManifestState::Own(_) | SelfManifestState::UnsupportedFormat { .. }
            )
        {
            updates.set(&copy_ref, prev_copy_oid, None);
        }
        return Ok(SelfSync {
            state: SelfManifestState::Missing,
            remote_oid: None,
            prev_seq: prev_copy_seq,
            rolled_back: false,
        });
    };

    let parsed = read(r_oid)?;
    let state = classify_self_manifest(Some(parsed), self_machine, self_site);
    let r_seq = parsed.seq();
    let prev_seq = match (prev_copy_seq, r_seq) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let rolled_back =
        matches!(&state, SelfManifestState::Own(m) if prev_copy_seq.is_some_and(|ps| m.seq < ps));

    // 非同位旧单回拨时，把抄本同步到远端最新（包括 forgotten / duplicate_machine / format 以便 status 现算）。
    if !rolled_back {
        updates.set(&copy_ref, prev_copy_oid, Some(r_oid));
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
    let seen_ref = refs::local_seen_machine_ref(remote_name, self_machine);
    let copy_ref = refs::local_remote_machine_ref(remote_name, self_machine);
    let local = repo.list_refs_many(&[&seen_ref, &copy_ref])?;
    let prev = local.get(&copy_ref);
    let ids: Vec<_> = remote_oid.map(str::to_string).into_iter().collect();
    let missing = repo.missing_commits(&ids)?;
    remote::fetch_round(repo, remote_name, &missing, timeout)?;
    let mut seen = Updates::default();
    seen.set(
        &seen_ref,
        local.get(&seen_ref).map(String::as_str),
        remote_oid,
    );
    seen.write(repo)?;
    let ids: Vec<_> = ids.into_iter().chain(prev.cloned()).collect();
    let sheets = manifest::read_commits_map(repo, &ids)?;
    let mut accepted = Updates::default();
    let result = accept_self_manifest(
        remote_name,
        self_machine,
        self_site,
        remote_oid,
        prev.map(String::as_str),
        &sheets,
        &mut accepted,
    )?;
    accepted.write(repo)?;
    Ok(result)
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
