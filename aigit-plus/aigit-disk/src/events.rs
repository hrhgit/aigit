//! `on-event`：只做门槛判断，该跑时脱开拉起 `aigit-disk sweep` 后立即退出 0。

use crate::config::Config;
use crate::state::{self, State};
use crate::{Repo, Result, now};
use aigit_plugin_kit::{fsutil, platform};
use serde_json::Value;
use std::path::Path;

/// 纯门槛判断：决定此刻要不要拉起脱开的 `sweep`。
pub fn should_trigger(
    cfg: &Config,
    state: Option<&State>,
    now_secs: i64,
    tight_now: bool,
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
    let elapsed = now_secs.saturating_sub(last_time);
    let interval = i64::try_from(cfg.interval).unwrap_or(i64::MAX);
    if elapsed >= interval {
        return true;
    }
    let Some(last) = &st.last else {
        return false;
    };
    if st
        .round_failure
        .as_ref()
        .is_some_and(|rf| rf.time >= last.time)
    {
        return false;
    }
    if completion_event {
        return true;
    }
    tight_now && last.cleaned > 0
}

fn has_completion_event(input: &[u8]) -> bool {
    std::str::from_utf8(input).ok().is_some_and(|text| {
        text.lines().any(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .is_some_and(|event| matches!(event["kind"].as_str(), Some("closed" | "landed")))
        })
    })
}

fn is_state_tight_now(cfg: &Config, st: &State) -> bool {
    if cfg.max_size.is_some_and(|limit| st.caches.bytes > limit) {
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
    if !cfg.auto || !platform::supports_process_table() {
        return Ok(());
    }

    let state = state::read(&repo.state_path()).ok().flatten();
    let tight_now = state
        .as_ref()
        .is_some_and(|st| is_state_tight_now(&cfg, st));

    if !crate::pending::due(repo)
        && !should_trigger(
            &cfg,
            state.as_ref(),
            now(),
            tight_now,
            has_completion_event(input),
        )
    {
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
            caches: CacheSummary::default(),
            filesystems: vec![],
            failures: Default::default(),
            round_failure: None,
        }
    }

    #[test]
    fn gate_rules_cover_initial_interval_tight_and_exhausted() {
        let cfg = Config::default(); // interval = 600

        // 没有状态文件 -> 跑。
        assert!(should_trigger(&cfg, None, 1000, false, false));

        // interval 之内且不紧 -> 不跑。
        let st_ok = state_with(1000, 1, false);
        assert!(!should_trigger(&cfg, Some(&st_ok), 1599, false, false));

        // interval 之内、空间紧、上一圈清出过东西 -> 跑。
        assert!(should_trigger(&cfg, Some(&st_ok), 1100, true, false));

        // interval 之内、空间紧、上一圈一块也没清出 -> 不跑，等 interval。
        let st_none = state_with(1000, 0, true);
        assert!(!should_trigger(&cfg, Some(&st_none), 1100, true, false));

        // 超过 interval -> 跑（哪怕上一圈没清出）。
        assert!(should_trigger(&cfg, Some(&st_none), 1600, true, false));
        assert!(should_trigger(&cfg, Some(&st_ok), 1600, false, false));
        assert!(should_trigger(&cfg, Some(&st_none), 1100, false, true));
    }

    #[test]
    fn gate_waits_interval_after_round_failure() {
        let cfg = Config::default(); // interval = 600

        // 1. 只有失败记录、没有 last：interval 内不跑（即便 tight），满 interval 后跑。
        let only_fail = State {
            version: STATE_VERSION,
            last: None,
            caches: CacheSummary::default(),
            filesystems: vec![],
            failures: Default::default(),
            round_failure: Some(RoundFailure {
                count: 1,
                error: "git failed".into(),
                since: 1000,
                time: 1000,
            }),
        };
        assert!(!should_trigger(&cfg, Some(&only_fail), 1599, false, false));
        assert!(!should_trigger(&cfg, Some(&only_fail), 1599, true, false));
        assert!(!should_trigger(&cfg, Some(&only_fail), 1599, false, true));
        assert!(should_trigger(&cfg, Some(&only_fail), 1600, false, false));

        // 2. 既有 last（清出过东西）又有更晚的失败记录：按失败时间算 interval，且紧时也不提前跑。
        let mut after_ok = state_with(1000, 2, false);
        after_ok.round_failure = Some(RoundFailure {
            count: 1,
            error: "hold failed".into(),
            since: 1200,
            time: 1200,
        });
        assert!(!should_trigger(&cfg, Some(&after_ok), 1700, false, false));
        assert!(!should_trigger(&cfg, Some(&after_ok), 1700, true, false));
        assert!(!should_trigger(&cfg, Some(&after_ok), 1700, false, true));
        assert!(should_trigger(&cfg, Some(&after_ok), 1800, false, false));

        // 3. 同一秒内先成功后失败（round_failure.time == last.time）：仍按失败算，紧时照常等 interval。
        let mut same_sec = state_with(1000, 2, false);
        same_sec.round_failure = Some(RoundFailure {
            count: 1,
            error: "same sec fail".into(),
            since: 1000,
            time: 1000,
        });
        assert!(!should_trigger(&cfg, Some(&same_sec), 1100, true, false));
        assert!(!should_trigger(&cfg, Some(&same_sec), 1100, false, true));
        assert!(should_trigger(&cfg, Some(&same_sec), 1600, false, false));
    }

    #[test]
    fn completion_events_bypass_the_scan_interval() {
        for kind in ["closed", "landed"] {
            let input = format!("{{\"kind\":\"{kind}\"}}\n");
            assert!(has_completion_event(input.as_bytes()), "{kind}");
        }
        assert!(!has_completion_event(br#"{"kind":"version"}"#));
    }
}
