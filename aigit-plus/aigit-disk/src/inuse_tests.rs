use super::*;
use crate::find::{CacheCandidate, CacheScope, CacheWhy};
use std::path::PathBuf;

fn sample_cache(written: i64, is_symlink: bool, has_mount: bool) -> MeasuredCache {
    MeasuredCache {
        candidate: CacheCandidate {
            path: PathBuf::from("/wt/a/target"),
            why: CacheWhy::Tag,
            scope: CacheScope::Worktree(PathBuf::from("/wt/a")),
            is_symlink,
            has_worktree: false,
            locked: false,
            protection: None,
        },
        root_fs: None,
        bytes: 4096,
        files: 1,
        written,
        has_mount,
    }
}

const NOW: i64 = 100_000;
const IDLE: u64 = 10_800;

fn judge(cache: &MeasuredCache, held: bool, tight: bool, now_mode: bool) -> Option<&'static str> {
    decide(cache, held, tight, now_mode, IDLE, NOW).reason()
}

#[test]
fn caches_stay_until_space_is_tight_and_recent_ones_stay_even_then() {
    let old = sample_cache(NOW - 20_000, false, false);
    let recent = sample_cache(NOW - 60, false, false);

    // 空间够：多旧都留着。
    assert_eq!(judge(&old, false, false, false), Some(REASON_SPACE));
    assert_eq!(judge(&recent, false, false, false), Some(REASON_SPACE));
    // 空间紧：旧的清，刚写过的和占着的留。
    assert_eq!(judge(&old, false, true, false), None);
    assert_eq!(judge(&recent, false, true, false), Some(REASON_RECENT));
    assert_eq!(judge(&old, true, true, false), Some(REASON_HELD));
    // `--now` 不看空间和写入时间，占着的仍然留。
    assert_eq!(judge(&recent, false, false, true), None);
    assert_eq!(judge(&recent, true, false, true), Some(REASON_HELD));
}

#[test]
fn structure_blocks_cleaning_even_with_now() {
    let link = sample_cache(0, true, false);
    let mount = sample_cache(0, false, true);
    let mut worktree = sample_cache(0, false, false);
    worktree.candidate.has_worktree = true;
    let mut mount_and_worktree = sample_cache(0, false, true);
    mount_and_worktree.candidate.has_worktree = true;
    for (tight, now_mode) in [(true, false), (false, true)] {
        assert_eq!(judge(&link, false, tight, now_mode), Some(REASON_LINK));
        assert_eq!(judge(&mount, false, tight, now_mode), Some(REASON_MOUNT));
        assert_eq!(
            judge(&worktree, true, tight, now_mode),
            Some(REASON_WORKTREE)
        );
        assert_eq!(
            judge(&mount_and_worktree, false, tight, now_mode),
            Some(REASON_MOUNT)
        );
    }
}
