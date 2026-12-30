//! The longer a command has run, the less CPU it gets while others want it.
//! A new command starts at normal priority, so it is hardly slowed by old ones,
//! and no estimate is needed. An idle machine still gives everyone full speed.
//! The steps were chosen by computation, see `docs/plan-native/test-scheduling.md`.

use crate::platform;
use std::time::Duration;

/// Seconds of the first level. Every further level is twice as long.
const FIRST: u64 = 10;
/// Each level is worth about 1.5 times less CPU than the one before.
const STEP: u32 = 2;
/// The lowest priority there is. It still gets a share, so long jobs end.
const LOWEST: i32 = 19;

fn nice_after(elapsed: Duration) -> i32 {
    let level = (elapsed.as_secs() / FIRST + 1).ilog2();
    (level * STEP).min(LOWEST as u32) as i32
}

/// One command's process group, lowered in place as it runs.
pub(crate) struct Priority {
    group: u32,
    nice: i32,
}

impl Priority {
    pub(crate) fn new(group: u32) -> Self {
        Self {
            group,
            nice: platform::nice(),
        }
    }

    /// Inside another test this process is lowered along with the outer group.
    /// Its own command is a separate group and has to follow.
    pub(crate) fn update(&mut self, elapsed: Duration) {
        let nice = nice_after(elapsed).max(platform::nice());
        if nice > self.nice && platform::lower_group(self.group, nice) {
            self.nice = nice;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_doubling_of_the_run_time_lowers_the_priority_once() {
        let at = |secs| nice_after(Duration::from_secs(secs));
        assert_eq!(
            [at(0), at(9), at(10), at(29), at(30), at(70)],
            [0, 0, 2, 2, 4, 6]
        );
        assert_eq!([at(5110), at(10_230), at(1_000_000)], [18, 19, 19]);
    }
}
