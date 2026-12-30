//! 一轮同步里各步的计时。

use aigit_plugin_kit::log::{self, Level};
use std::path::Path;
use std::time::{Duration, Instant};

/// 一轮跑得久时，把各步用时记进日志。中途出错返回也会记。
pub(crate) struct Steps<'a> {
    dir: &'a Path,
    started: Instant,
    last: Instant,
    spent: Vec<(&'static str, u128)>,
}

const SLOW_ROUND: Duration = Duration::from_secs(5);

impl<'a> Steps<'a> {
    pub(crate) fn start(dir: &'a Path, started: Instant) -> Self {
        Self {
            dir,
            started,
            last: started,
            spent: Vec::new(),
        }
    }

    pub(crate) fn done(&mut self, name: &'static str) {
        let now = Instant::now();
        self.spent.push((name, (now - self.last).as_millis()));
        self.last = now;
    }
}

impl Drop for Steps<'_> {
    fn drop(&mut self) {
        if self.started.elapsed() < SLOW_ROUND {
            return;
        }
        let steps: Vec<_> = self
            .spent
            .iter()
            .map(|(name, ms)| format!("{name} {ms}"))
            .collect();
        let text = format!(
            "同步一轮用了 {} 毫秒：{}",
            self.started.elapsed().as_millis(),
            steps.join("，")
        );
        log::write_in(self.dir, Level::Info, Some("slow_round"), &text, None);
    }
}
