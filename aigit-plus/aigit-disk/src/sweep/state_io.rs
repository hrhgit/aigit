//! 清理循环的 `state.json` 戳探测与摘要构造。

use super::SweepAcc;
use crate::config::Config;
use crate::inuse;
use crate::remove::{DiskWorkspace, check_optional_regular_file, map_error};
use crate::report::CacheReport;
use crate::space::SpaceTracker;
use crate::state::{self, CacheSummary, FsRecord, KeptSummary, LastRun, STATE_VERSION, State};
use crate::{Result, err};
use aigit_plugin_kit::platform::{self, FileIdentity};
use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::path::Path;
use std::time::SystemTime;

/// `state.json` 轻量元数据戳，用于持锁前后识别并发清理是否已先行落盘。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StateStamp {
    len: u64,
    modified: Option<SystemTime>,
    dev_ino: Option<(u64, u64)>,
    win_id: Option<FileIdentity>,
}

impl StateStamp {
    fn from_meta(path: &Path, meta: &Metadata) -> Self {
        let dev_ino = platform::file_disk_info(meta)
            .hardlink
            .map(|(dev, ino, _)| (dev, ino));
        let win_id = if dev_ino.is_none() {
            platform::file_identity(path)
        } else {
            None
        };
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            dev_ino,
            win_id,
        }
    }
}

/// 不跟随软链接探测 `disk/state.json` 的元数据戳；`disk/` 或 `state.json` 为软链接时直接报 `unsafe_path`。
pub(super) fn probe_state_stamp(state_dir: &Path) -> Result<Option<StateStamp>> {
    let clean = crate::prune_guard::strip_trailing_sep(state_dir);
    match fs::symlink_metadata(&clean) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => {
            return err(
                "unsafe_path",
                format!(
                    "disk 状态目录不是真实目录（可能是软链接）：{}",
                    clean.display()
                ),
            );
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let state_path = clean.join("state.json");
    match fs::symlink_metadata(&state_path) {
        Ok(m) if m.file_type().is_file() => Ok(Some(StateStamp::from_meta(&state_path, &m))),
        Ok(_) => err(
            "unsafe_path",
            "disk/state.json 不是普通文件（可能是软链接或目录）",
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn save_state(
    disk: &DiskWorkspace,
    cfg: &Config,
    tracker: &mut SpaceTracker,
    discovered_paths: &HashSet<String>,
    acc: &SweepAcc,
    remaining_count: usize,
    started_at: i64,
    exhausted: bool,
) -> Result<()> {
    let state_path = disk.state_dir().join("state.json");
    check_optional_regular_file(&state_path, "disk/state.json").map_err(map_error)?;
    let prev = state::read(&state_path).ok().flatten().unwrap_or_default();
    let next_state = build_next_state(
        &prev,
        cfg,
        tracker,
        discovered_paths,
        acc,
        remaining_count,
        started_at,
        exhausted,
    );
    state::write(&state_path, &next_state)
}

#[allow(clippy::too_many_arguments)]
fn build_next_state(
    prev: &State,
    cfg: &Config,
    tracker: &mut SpaceTracker,
    discovered_paths: &HashSet<String>,
    acc: &SweepAcc,
    remaining_count: usize,
    started_at: i64,
    exhausted: bool,
) -> State {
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
    State {
        version: STATE_VERSION,
        last: Some(LastRun {
            time: started_at,
            cleaned: acc.cleaned.len(),
            freed: acc.freed,
            exhausted,
            top_kept,
        }),
        project_bytes: tracker.project.as_ref().map(|usage| usage.bytes),
        build_evictions: acc
            .evicted
            .iter()
            .map(|p| (p.clone(), prev.build_evictions.contains_key(p)))
            .collect(),
        caches: CacheSummary {
            count: remaining_count,
            bytes: acc.total_cache_bytes,
        },
        filesystems,
        failures,
        round_failure: None,
    }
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
            reason: inuse::describe_reason(k.reason),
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
