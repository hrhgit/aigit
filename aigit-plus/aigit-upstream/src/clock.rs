//! 时钟：可以替换的接口，测试里用假的。另有重连的退避。

use std::time::Duration;

pub trait Clock {
    /// 从某个起点算起过了多久，只往前走。
    fn now(&self) -> Duration;
    /// Unix 秒，记警报的时间用。
    fn unix(&self) -> i64;
    fn sleep(&self, d: Duration);
}

/// 真的时钟。
pub struct SystemClock {
    start: std::time::Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: std::time::Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
    fn unix(&self) -> i64 {
        aigit_plugin_kit::now()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// 假时钟：`sleep` 只是把时间往前拨。
#[derive(Default)]
pub struct FakeClock {
    at: std::cell::Cell<Duration>,
}

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        self.at.get()
    }
    fn unix(&self) -> i64 {
        1_800_000_000 + self.at.get().as_secs() as i64
    }
    fn sleep(&self, d: Duration) {
        self.at.set(self.at.get() + d);
    }
}

/// 断了之后隔多久再连：从 1 秒起每次加倍，最长 1 分钟；连上就从头算。
#[derive(Debug, Clone)]
pub struct Backoff {
    next: Duration,
}

pub const BACKOFF_MIN: Duration = Duration::from_secs(1);
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);

impl Default for Backoff {
    fn default() -> Self {
        Self { next: BACKOFF_MIN }
    }
}

impl Backoff {
    /// 这一次等多久，并把下一次加倍。
    pub fn wait(&mut self) -> Duration {
        let now = self.next;
        self.next = (self.next * 2).min(BACKOFF_MAX);
        now
    }

    pub fn reset(&mut self) {
        self.next = BACKOFF_MIN;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_up_to_a_minute_and_starts_over() {
        let mut b = Backoff::default();
        let waits: Vec<u64> = (0..9).map(|_| b.wait().as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        b.reset();
        assert_eq!(b.wait().as_secs(), 1);
    }

    #[test]
    fn fake_clock_moves_only_when_slept() {
        let c = FakeClock::default();
        assert_eq!(c.now(), Duration::ZERO);
        c.sleep(Duration::from_secs(5));
        assert_eq!(c.now().as_secs(), 5);
        assert_eq!(c.unix(), 1_800_000_005);
    }
}
