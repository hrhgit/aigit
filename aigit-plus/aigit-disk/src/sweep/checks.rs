//! 清理循环内的短期缓存（进程表、占位结果与复核状态）。

use super::snapshot;
use crate::inuse;
use crate::{Repo, Result};
use aigit_plugin_kit::fsutil::DirMap;
use aigit_plugin_kit::platform::ProcessTable;
use std::collections::HashSet;
use std::path::Path;

pub(super) struct LiveChecks {
    seq: u64,
    procs: Option<(Option<ProcessTable>, u64)>,
    ignored: HashSet<u32>,
    /// 最近一次进程表里有几个进程读不全。
    pub skipped: Option<usize>,
    held: DirMap<(bool, u64)>,
    pub review: snapshot::Review,
}

impl LiveChecks {
    pub(super) fn new() -> Self {
        Self {
            seq: 0,
            procs: None,
            ignored: HashSet::new(),
            skipped: None,
            held: DirMap::new(),
            review: snapshot::Review::default(),
        }
    }

    pub(super) fn begin_item(&mut self) {
        self.seq = self.seq.saturating_add(1);
    }

    pub(super) fn invalidate(&mut self) {
        self.procs = None;
        self.ignored.clear();
        self.held = DirMap::new();
    }

    pub(super) fn ensure_procs(
        &mut self,
        repo: &Repo,
        need_fresh: bool,
        now_mode: bool,
    ) -> Result<(Option<&ProcessTable>, &HashSet<u32>)> {
        self.ensure_procs_with(need_fresh, now_mode, || {
            crate::process::read_for_clean(repo, now_mode)
        })
    }

    fn ensure_procs_with<F>(
        &mut self,
        need_fresh: bool,
        now_mode: bool,
        fetch: F,
    ) -> Result<(Option<&ProcessTable>, &HashSet<u32>)>
    where
        F: FnOnce() -> Result<Option<ProcessTable>>,
    {
        // 范围外的缓存允许没有进程表，不能代替 `--now` 目标自己的检查。
        let reusable = self.procs.as_ref().is_some_and(|(table, seq)| {
            (!need_fresh || *seq == self.seq)
                && (!now_mode || table.is_some())
        });
        if !reusable {
            let table = fetch()?;
            self.skipped = table.as_ref().map(|t| t.skipped);
            self.ignored = table
                .as_ref()
                .map(|t| inuse::ancestor_pids(t, std::process::id()))
                .unwrap_or_default();
            self.procs = Some((table, self.seq));
        }
        Ok((
            self.procs.as_ref().and_then(|(t, _)| t.as_ref()),
            &self.ignored,
        ))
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
    use aigit_plugin_kit::platform::ProcessTable;
    use std::path::Path;

    fn empty_procs() -> Option<ProcessTable> {
        Some(ProcessTable {
            procs: Vec::new(),
            skipped: 0,
        })
    }

    #[test]
    fn live_checks_skips_redundant_fetch_within_same_item() {
        let mut checks = LiveChecks::new();
        let (mut proc_calls, mut held_calls) = (0usize, 0usize);
        let (wt1, wt2) = (Path::new("/tmp/wt-live-1"), Path::new("/tmp/wt-live-2"));
        let check = |c: &mut LiveChecks, wt: &Path, fresh: bool, pc: &mut usize, hc: &mut usize| {
            c.ensure_procs_with(fresh, false, || {
                *pc += 1;
                Ok(empty_procs())
            })
            .unwrap();
            assert!(
                !c.held_for_with(wt, fresh, |_| {
                    *hc += 1;
                    Ok(false)
                })
                .unwrap()
            );
        };

        checks.begin_item();
        check(&mut checks, wt1, false, &mut proc_calls, &mut held_calls);
        check(&mut checks, wt1, true, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (1, 1));

        checks.invalidate();
        checks.begin_item();
        check(&mut checks, wt1, false, &mut proc_calls, &mut held_calls);
        check(&mut checks, wt1, true, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (2, 2));

        checks.begin_item();
        check(&mut checks, wt2, false, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (2, 3));
        check(&mut checks, wt2, true, &mut proc_calls, &mut held_calls);
        assert_eq!((proc_calls, held_calls), (3, 3));
    }
}
