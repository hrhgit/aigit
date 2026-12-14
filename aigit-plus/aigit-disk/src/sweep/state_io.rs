//! 清理循环的 `state.json` 句柄读写与摘要构造。

use super::SweepAcc;
use crate::config::Config;
use crate::inuse;
use crate::remove::PinnedDisk;
use crate::report::CacheReport;
use crate::space::SpaceTracker;
use crate::state::{self, CacheSummary, FsRecord, KeptSummary, LastRun, STATE_VERSION, State};
use crate::{Result, err};
use aigit_plugin_kit::platform::{DirFd, DirStat, EntryType, is_symlink_or_not_dir_error};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::Path;

pub(super) fn read_state_stat_in_dir(disk_fd: &DirFd) -> Result<Option<DirStat>> {
    match disk_fd.stat_entry(OsStr::new("state.json")) {
        Ok(st) if st.kind == EntryType::File => Ok(Some(st)),
        Ok(_) => err(
            "unsafe_path",
            "disk/state.json 不是普通文件（可能是软链接或目录）",
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn probe_state_stat(state_dir: &Path) -> Result<Option<DirStat>> {
    let clean = crate::prune_guard::strip_trailing_sep(state_dir);
    match DirFd::open_absolute(&clean) {
        Ok((disk_fd, _)) => read_state_stat_in_dir(&disk_fd),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) if is_symlink_or_not_dir_error(&e) => err(
            "unsafe_path",
            format!("disk 状态目录不是真实目录（可能是软链接）：{e}"),
        ),
        Err(e) => Err(e.into()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn save_state_pinned(
    disk: &PinnedDisk,
    cfg: &Config,
    tracker: &mut SpaceTracker,
    discovered_paths: &HashSet<String>,
    acc: &SweepAcc,
    remaining_count: usize,
    started_at: i64,
    exhausted: bool,
) -> Result<()> {
    if !disk.matches_path_now() {
        return err(
            "unsafe_path",
            format!("写入状态前 disk 目录链已变化：{}", disk.path.display()),
        );
    }
    let _ = read_state_stat_in_dir(&disk.fd)?;
    let prev = state::read_pinned(&disk.fd)
        .ok()
        .flatten()
        .unwrap_or_default();
    let fail_tuples: Vec<(String, String, Option<String>)> = acc
        .failed_records
        .iter()
        .map(|(p, e, d, _)| (p.clone(), e.clone(), d.clone()))
        .collect();
    let failures = state::update_failures(
        &prev.failures,
        discovered_paths,
        &acc.cleaned_paths,
        &fail_tuples,
        started_at,
    );
    let top_kept = build_top_kept(&acc.kept, &acc.failed_records);
    let filesystems: Vec<FsRecord> = tracker
        .snapshots(cfg)
        .into_iter()
        .map(|s| FsRecord {
            path: s.path.to_string_lossy().into_owned(),
        })
        .collect();
    let next_state = State {
        version: STATE_VERSION,
        last: Some(LastRun {
            time: started_at,
            cleaned: acc.cleaned.len(),
            freed: acc.freed,
            exhausted,
            top_kept,
        }),
        caches: CacheSummary {
            count: remaining_count,
            bytes: acc.total_cache_bytes,
        },
        filesystems,
        failures,
        round_failure: None,
    };
    state::write_pinned(&disk.fd, &next_state)
}

fn build_top_kept(
    kept: &[CacheReport],
    failed: &[(String, String, Option<String>, u64)],
) -> Vec<KeptSummary> {
    let mut items: Vec<KeptSummary> = kept
        .iter()
        .map(|k| KeptSummary {
            path: k.path.clone(),
            bytes: k.bytes,
            reason: inuse::describe_reason(k.reason, &k.pids),
        })
        .collect();
    for (path, err, _, bytes) in failed {
        items.push(KeptSummary {
            path: path.clone(),
            bytes: *bytes,
            reason: format!("删除失败：{err}"),
        });
    }
    items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    items.truncate(5);
    items
}
