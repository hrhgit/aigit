//! 清理循环内的短期缓存（占位结果与复核状态）。

use super::snapshot;
use crate::Result;
use crate::inuse;
use aigit_plugin_kit::fsutil::DirMap;
use std::path::Path;

pub(super) struct LiveChecks {
    seq: u64,
    held: DirMap<(bool, u64)>,
    pub review: snapshot::Review,
}

impl LiveChecks {
    pub(super) fn new() -> Self {
        Self {
            seq: 0,
            held: DirMap::new(),
            review: snapshot::Review::default(),
        }
    }

    pub(super) fn begin_item(&mut self) {
        self.seq = self.seq.saturating_add(1);
    }

    pub(super) fn invalidate(&mut self) {
        self.held = DirMap::new();
    }

    pub(super) fn held_for(&mut self, wt: &Path, need_fresh: bool) -> Result<bool> {
        self.held_for_with(wt, need_fresh, inuse::is_worktree_held)
    }

    fn held_for_with<F>(&mut self, wt: &Path, need_fresh: bool, fetch: F) -> Result<bool>
    where
        F: FnOnce(&Path) -> Result<bool>,
    {
        if let Some(&(h, s)) = self.held.get(wt)
            && (!need_fresh || s == self.seq)
        {
            return Ok(h);
        }
        let h = fetch(wt)?;
        self.held.insert(wt.to_path_buf(), (h, self.seq));
        Ok(h)
    }
}

#[cfg(test)]
mod tests {
    use super::LiveChecks;
    use std::path::Path;

    #[test]
    fn hold_is_asked_once_per_item_and_again_after_invalidate() {
        let mut checks = LiveChecks::new();
        let mut calls = 0usize;
        let (wt1, wt2) = (Path::new("/tmp/wt-live-1"), Path::new("/tmp/wt-live-2"));
        let mut check = |c: &mut LiveChecks, wt: &Path, fresh: bool| {
            let held = c.held_for_with(wt, fresh, |_| {
                calls += 1;
                Ok(false)
            });
            assert!(!held.unwrap());
            calls
        };

        checks.begin_item();
        check(&mut checks, wt1, false);
        assert_eq!(check(&mut checks, wt1, true), 1);

        checks.invalidate();
        checks.begin_item();
        check(&mut checks, wt1, false);
        assert_eq!(check(&mut checks, wt1, true), 2);

        checks.begin_item();
        assert_eq!(check(&mut checks, wt1, false), 2);
        assert_eq!(check(&mut checks, wt2, false), 3);
        assert_eq!(check(&mut checks, wt1, true), 4);
    }
}
