//! `on-event`：只做门槛判断，该跑时脱开拉起 `aigit-disk sweep` 后立即退出 0。

use crate::config::Config;
use crate::state::{self, State};
use crate::{Repo, Result, now};
use aigit_plugin_kit::{fsutil, platform};
use std::path::Path;

/// 纯门槛判断：决定此刻要不要拉起脱开的 `sweep`。
pub fn should_trigger(cfg: &Config, state: Option<&State>, now_secs: i64, tight_now: bool) -> bool {
    let Some(st) = state else {
        return true;
    };
    let Some(last) = &st.last else {
        return true;
    };
    let elapsed = now_secs.saturating_sub(last.time);
    let interval = i64::try_from(cfg.interval).unwrap_or(i64::MAX);
    if elapsed >= interval {
        return true;
    }
    tight_now && last.cleaned > 0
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
pub fn handle(repo: &Repo) -> Result<()> {
    let cfg = Config::load(repo)?;
    if !cfg.auto || !platform::supports_process_table() {
        return Ok(());
    }

    let state = state::read(&repo.state_path()).ok().flatten();
    let tight_now = state
        .as_ref()
        .is_some_and(|st| is_state_tight_now(&cfg, st));

    if !should_trigger(&cfg, state.as_ref(), now(), tight_now) {
        return Ok(());
    }

    // 另一圈正拿着锁就不必多起一次子进程。
    if fsutil::probe_lock_busy(&repo.lock_path()).unwrap_or(false) {
        return Ok(());
    }

    let exe = std::env::current_exe()?;
    platform::spawn_detached(
        &exe,
        &["sweep"],
        &repo.common_dir,
        &repo.sweep_log_path(),
        &[],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{CacheSummary, LastRun, STATE_VERSION};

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
        }
    }

    #[test]
    fn gate_rules_cover_initial_interval_tight_and_exhausted() {
        let cfg = Config::default(); // interval = 600

        // 没有状态文件 -> 跑。
        assert!(should_trigger(&cfg, None, 1000, false));

        // interval 之内且不紧 -> 不跑。
        let st_ok = state_with(1000, 1, false);
        assert!(!should_trigger(&cfg, Some(&st_ok), 1599, false));

        // interval 之内、空间紧、上一圈清出过东西 -> 跑。
        assert!(should_trigger(&cfg, Some(&st_ok), 1100, true));

        // interval 之内、空间紧、上一圈一块也没清出 -> 不跑，等 interval。
        let st_none = state_with(1000, 0, true);
        assert!(!should_trigger(&cfg, Some(&st_none), 1100, true));

        // 超过 interval -> 跑（哪怕上一圈没清出）。
        assert!(should_trigger(&cfg, Some(&st_none), 1600, true));
        assert!(should_trigger(&cfg, Some(&st_ok), 1600, false));
    }
}
