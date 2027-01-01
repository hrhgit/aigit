//! `on-event`：只做门槛判断，该跑时脱开拉起 `aigit-disk sweep` 后立即退出 0。

use crate::config::Config;
use crate::state::{self, State};
use crate::{Repo, Result, now};
use aigit_plugin_kit::{fsutil, platform};
use serde_json::Value;
use std::path::Path;

/// 纯门槛判断：决定此刻要不要拉起脱开的 `sweep`。
///
/// 空间够就不跑。`measure` 表示光看剩余空间不够（设了项目或缓存上限，或接入了新目录），
/// 每隔 `interval` 仍要量一遍。
pub fn should_trigger(
    cfg: &Config,
    state: Option<&State>,
    now_secs: i64,
    tight_now: bool,
    measure: bool,
    completion_event: bool,
) -> bool {
    let Some(st) = state else {
        return true;
    };
    let last_time = match (&st.last, &st.round_failure) {
        (Some(last), Some(rf)) => last.time.max(rf.time),
        (Some(last), None) => last.time,
        (None, Some(rf)) => rf.time,
        (None, None) => return true,
    };
    let interval = i64::try_from(cfg.interval).unwrap_or(i64::MAX);
    let waited = now_secs.saturating_sub(last_time) >= interval;
    let failed_last = st
        .round_failure
        .as_ref()
        .is_some_and(|rf| st.last.as_ref().is_none_or(|last| rf.time >= last.time));
    if failed_last {
        return waited;
    }
    if !tight_now {
        return measure && waited;
    }
    waited || completion_event || st.last.as_ref().is_some_and(|last| last.cleaned > 0)
}

fn has_event(input: &[u8], kinds: &[&str]) -> bool {
    std::str::from_utf8(input).ok().is_some_and(|text| {
        text.lines().any(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .and_then(|event| event["kind"].as_str().map(|kind| kinds.contains(&kind)))
                .unwrap_or(false)
        })
    })
}

fn is_state_tight_now(cfg: &Config, st: &State) -> bool {
    if cfg.max_size.is_some_and(|limit| st.caches.bytes > limit)
        || st
            .project_bytes
            .zip(cfg.max_project_size)
            .is_some_and(|(used, limit)| used > limit)
    {
        return true;
    }
    for fs_rec in &st.filesystems {
        if let Ok(sp) = platform::fs_space(Path::new(&fs_rec.path))
            && cfg.min_free.is_tight(sp.total, sp.free)
        {
            return true;
        }
    }
    false
}

/// 处理 `aigit-disk on-event`：不扫目录、不调 aigit；门槛通过则脱开起 `aigit-disk sweep`。
pub fn handle(repo: &Repo, input: &[u8]) -> Result<()> {
    let cfg = Config::load(repo)?;
    if !cfg.auto {
        return Ok(());
    }

    let state = state::read(&repo.state_path()).ok().flatten();
    let tight_now = state
        .as_ref()
        .is_some_and(|st| is_state_tight_now(&cfg, st));

    if !should_trigger(
        &cfg,
        state.as_ref(),
        now(),
        tight_now,
        cfg.max_size.is_some()
            || cfg.max_project_size.is_some()
            || has_event(input, &["dir_connected"]),
        has_event(input, &["closed", "landed"]),
    ) {
        // 只接续无人处理的旧任务。正常清理持锁期间也有 sweeping，
        // 它可能刚好在探锁前清掉标记并退出，所以看到锁空闲后再核实。
        if crate::pending::due(repo)
            && !fsutil::probe_lock_busy(&repo.lock_path())?
            && crate::pending::due(repo)
        {
            return crate::pending::spawn(repo, "event");
        }
        return Ok(());
    }

    if input.is_empty() && fsutil::probe_lock_busy(&repo.lock_path())? {
        return Ok(());
    }
    crate::pending::mark(repo)?;
    if fsutil::probe_lock_busy(&repo.lock_path())? {
        return Ok(());
    }
    crate::pending::spawn(repo, "event")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{CacheSummary, LastRun, RoundFailure, STATE_VERSION};

    fn state_with(time: i64, cleaned: usize, exhausted: bool) -> State {
        State {
            version: STATE_VERSION,
            last: Some(LastRun {
                time,
                cleaned,
                freed: 0,
                exhausted,
                top_kept: vec![],
            }),
            project_bytes: None,
            build_evictions: Default::default(),
            caches: CacheSummary::default(),
            filesystems: vec![],
            failures: Default::default(),
            round_failure: None,
        }
    }

    #[test]
    fn project_pressure_uses_last_observation_and_current_limit() {
        let mut cfg = Config {
            max_project_size: Some(1024),
            ..Default::default()
        };
        let mut state = state_with(100, 0, true);
        assert!(!is_state_tight_now(&cfg, &state));
        state.project_bytes = Some(1025);
        assert!(is_state_tight_now(&cfg, &state));
        cfg.max_project_size = Some(1025);
        assert!(!is_state_tight_now(&cfg, &state));
    }

    #[test]
    fn gate_runs_only_when_tight_or_measuring_is_needed() {
        let cfg = Config::default(); // interval = 600
        let run = |st: Option<&State>, now, tight, measure, done| {
            should_trigger(&cfg, st, now, tight, measure, done)
        };
        // 没有状态文件 -> 跑。
        assert!(run(None, 1000, false, false, false));

        // 空间够：多久、落没落地都不跑；要量合计或有新目录时隔 interval 量一遍。
        let cleaned = state_with(1000, 1, false);
        assert!(!run(Some(&cleaned), 9999, false, false, true));
        assert!(!run(Some(&cleaned), 1599, false, true, true));
        assert!(run(Some(&cleaned), 1600, false, true, false));

        // 空间紧：上一圈清出过东西或刚落地就跑，否则等 interval。
        let nothing = state_with(1000, 0, true);
        assert!(run(Some(&cleaned), 1100, true, false, false));
        assert!(!run(Some(&nothing), 1100, true, false, false));
        assert!(run(Some(&nothing), 1100, true, false, true));
        assert!(run(Some(&nothing), 1600, true, false, false));
    }

    #[test]
    fn gate_waits_interval_after_round_failure() {
        let cfg = Config::default(); // interval = 600
        let failure = |time| {
            Some(RoundFailure {
                count: 1,
                error: "git failed".into(),
                since: time,
                time,
            })
        };
        let mut only_fail = state_with(0, 0, false);
        only_fail.last = None;
        only_fail.round_failure = failure(1000);
        // 同一秒内先成功后失败也按失败算。
        let mut same_second = state_with(1000, 2, false);
        same_second.round_failure = failure(1000);
        for st in [&only_fail, &same_second] {
            assert!(!should_trigger(&cfg, Some(st), 1599, true, true, true));
            assert!(should_trigger(&cfg, Some(st), 1600, false, false, false));
        }
        let mut after_ok = state_with(1000, 2, false);
        after_ok.round_failure = failure(1200);
        assert!(!should_trigger(
            &cfg,
            Some(&after_ok),
            1700,
            true,
            true,
            true
        ));
        assert!(should_trigger(
            &cfg,
            Some(&after_ok),
            1800,
            false,
            false,
            false
        ));
    }

    #[test]
    fn event_kinds_are_read_from_json_lines() {
        let done = ["closed", "landed"];
        assert!(has_event(
            b"{\"kind\":\"version\"}\n{\"kind\":\"landed\"}\n",
            &done
        ));
        assert!(!has_event(br#"{"kind":"version"}"#, &done));
    }
}
