//! 状态文件 `<数据目录>/disk/state.json`：只记算不出来的，原子写。

use crate::{Error, Result};
use aigit_plugin_kit::fsutil;
use aigit_plugin_kit::platform::DirFd;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub const STATE_VERSION: u32 = 1;
/// 同一块缓存连着失败达到这次数就出 `clean_failed` 警报。
pub const CLEAN_FAILED_THRESHOLD: u32 = 3;

/// 持久化状态。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub last: Option<LastRun>,
    pub caches: CacheSummary,
    #[serde(default)]
    pub filesystems: Vec<FsRecord>,
    #[serde(default)]
    pub failures: BTreeMap<String, FailureRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_failure: Option<RoundFailure>,
}

/// 自动清理整圈失败的连续记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundFailure {
    /// 连续失败的圈数。
    pub count: u32,
    /// 最近一次失败的出错文字。
    pub error: String,
    /// 第一次失败的时间（Unix 秒）。
    pub since: i64,
    /// 最近一次失败那一圈的开始时间（Unix 秒）。
    pub time: i64,
}

/// 上一圈清理的摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastRun {
    /// 上一圈开始时间（Unix 秒）。
    pub time: i64,
    /// 清掉的块数。
    pub cleaned: usize,
    /// 释放的字节数。
    pub freed: u64,
    /// 结束时是否仍然空间紧且没有可清的了。
    pub exhausted: bool,
    /// 结束时剩下的最大几块（给 `low_space` 警报正文用）。
    #[serde(default)]
    pub top_kept: Vec<KeptSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeptSummary {
    pub path: String,
    pub bytes: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheSummary {
    pub count: usize,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsRecord {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailureRecord {
    pub count: u32,
    pub error: String,
    pub since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

/// 只读读取状态文件；不存在返回 `Ok(None)`，损坏返回 `state` 错误。
pub fn read(path: &Path) -> Result<Option<State>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let state: State = serde_json::from_slice(&bytes)
        .map_err(|e| Error::new("state", format!("读取 {} 失败：{e}", path.display())))?;
    Ok(Some(state))
}

/// 相对已钉住的 `disk/` 目录句柄读取状态文件（绝不经路径打开）。
pub(crate) fn read_pinned(disk_fd: &DirFd) -> Result<Option<State>> {
    let bytes = match disk_fd.read_file(OsStr::new("state.json")) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let state: State = serde_json::from_slice(&bytes)
        .map_err(|e| Error::new("state", format!("读取 state.json 失败：{e}")))?;
    Ok(Some(state))
}

/// 原子写入状态文件。
pub fn write(path: &Path, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    fsutil::write_atomic(path, &bytes, true, false)?;
    Ok(())
}

/// 相对已钉住的 `disk/` 目录句柄原子写入 `state.json`（绝不经路径打开）。
pub(crate) fn write_pinned(disk_fd: &DirFd, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    disk_fd.write_file_atomic(OsStr::new("state.json"), &bytes, true)?;
    Ok(())
}

fn apply_round_failure(mut st: State, error: &str, started_at: i64) -> State {
    if st.version == 0 {
        st.version = STATE_VERSION;
    }
    match &mut st.round_failure {
        Some(rf) => {
            rf.count = rf.count.saturating_add(1);
            rf.error = error.to_string();
            rf.time = started_at;
        }
        None => {
            st.round_failure = Some(RoundFailure {
                count: 1,
                error: error.to_string(),
                since: started_at,
                time: started_at,
            });
        }
    }
    st
}

/// 记一次自动整圈失败：读现有状态（不存在或损坏当空的），累加 `round_failure`，其余字段原样原子写回。
pub fn record_round_failure(path: &Path, error: &str, started_at: i64) -> Result<()> {
    let st = read(path).ok().flatten().unwrap_or_default();
    let st = apply_round_failure(st, error, started_at);
    write(path, &st)
}

/// 相对已钉住的 `disk/` 目录句柄记录自动整圈失败。
pub(crate) fn record_round_failure_pinned(
    disk_fd: &DirFd,
    error: &str,
    started_at: i64,
) -> Result<()> {
    let st = read_pinned(disk_fd).ok().flatten().unwrap_or_default();
    let st = apply_round_failure(st, error, started_at);
    write_pinned(disk_fd, &st)
}

/// 按本圈结果更新连续失败计数：
/// - 不在本圈发现集合里、或者本圈删成了的路径从记录里移除；
/// - 本圈失败的路径计数 +1（首次失败记 `now_secs` 为 `since`）；
/// - 仍在缓存集合里但本圈未尝试删（留着）的保持原计数不变。
pub fn update_failures(
    prev: &BTreeMap<String, FailureRecord>,
    discovered: &HashSet<String>,
    cleaned: &HashSet<String>,
    failed: &[(String, String, Option<String>)],
    now_secs: i64,
) -> BTreeMap<String, FailureRecord> {
    let mut next: BTreeMap<String, FailureRecord> = prev
        .iter()
        .filter(|(p, _)| discovered.contains(*p) && !cleaned.contains(*p))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    for (path, err, dir) in failed {
        let entry = next
            .entry(path.clone())
            .and_modify(|rec| {
                rec.count = rec.count.saturating_add(1);
                rec.error = err.clone();
                if dir.is_some() {
                    rec.dir = dir.clone();
                }
            })
            .or_insert_with(|| FailureRecord {
                count: 1,
                error: err.clone(),
                since: now_secs,
                dir: dir.clone(),
            });
        let _ = entry;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_counts_increment_and_clear_when_cleaned_or_gone() {
        let disc: HashSet<String> = ["/a".into(), "/b".into(), "/c".into()].into();
        let none: HashSet<String> = HashSet::new();

        let f1 = update_failures(
            &BTreeMap::new(),
            &disc,
            &none,
            &[
                ("/a".into(), "eacces".into(), Some("/wt".into())),
                ("/b".into(), "ebusy".into(), None),
            ],
            100,
        );
        assert_eq!(f1["/a"].count, 1);
        assert_eq!(f1["/a"].since, 100);
        assert_eq!(f1["/a"].dir.as_deref(), Some("/wt"));

        // 第二圈：/a 再失败，/b 删成了，/c 留着没动。
        let cleaned: HashSet<String> = ["/b".into()].into();
        let f2 = update_failures(
            &f1,
            &disc,
            &cleaned,
            &[("/a".into(), "eacces2".into(), Some("/wt".into()))],
            200,
        );
        assert_eq!(f2["/a"].count, 2);
        assert_eq!(f2["/a"].since, 100);
        assert!(!f2.contains_key("/b"));

        // 第三圈：/a 不再被认成缓存 -> 移除。
        let disc2: HashSet<String> = ["/c".into()].into();
        let f3 = update_failures(&f2, &disc2, &none, &[], 300);
        assert!(f3.is_empty());
    }

    #[test]
    fn record_round_failure_creates_increments_preserves_fields_and_recovers_corrupt() {
        let dir = std::env::temp_dir().join(format!("aigit-disk-state-rf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("state.json");

        // 1. 不存在时新建：version=1, count=1, since=time。
        record_round_failure(&path, "first err", 1000).unwrap();
        let st1 = read(&path).unwrap().unwrap();
        assert_eq!(st1.version, STATE_VERSION);
        assert!(st1.last.is_none());
        let rf1 = st1.round_failure.unwrap();
        assert_eq!(rf1.count, 1);
        assert_eq!(rf1.error, "first err");
        assert_eq!(rf1.since, 1000);
        assert_eq!(rf1.time, 1000);

        // 2. 已有 last 与 failures 时，再失败只更新 round_failure，其余字段原样保留。
        let mut with_last = State {
            version: STATE_VERSION,
            last: Some(LastRun {
                time: 900,
                cleaned: 2,
                freed: 4096,
                exhausted: false,
                top_kept: vec![],
            }),
            caches: CacheSummary {
                count: 1,
                bytes: 1024,
            },
            filesystems: vec![FsRecord {
                path: "/tmp".into(),
            }],
            failures: BTreeMap::from([(
                "/c".into(),
                FailureRecord {
                    count: 1,
                    error: "perm".into(),
                    since: 900,
                    dir: Some("/wt".into()),
                },
            )]),
            round_failure: Some(rf1),
        };
        write(&path, &with_last).unwrap();
        record_round_failure(&path, "second err", 1600).unwrap();
        let st2 = read(&path).unwrap().unwrap();
        assert_eq!(st2.last.as_ref().unwrap().cleaned, 2);
        assert_eq!(st2.caches.bytes, 1024);
        assert_eq!(st2.filesystems.len(), 1);
        assert_eq!(st2.failures["/c"].count, 1);
        let rf2 = st2.round_failure.unwrap();
        assert_eq!(rf2.count, 2);
        assert_eq!(rf2.error, "second err");
        assert_eq!(rf2.since, 1000);
        assert_eq!(rf2.time, 1600);

        // 3. round_failure 为 None 时不写出该字段。
        with_last.round_failure = None;
        write(&path, &with_last).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("round_failure"), "unexpected key in: {raw}");

        // 4. 文件损坏时当空的重建。
        fs::write(&path, b"{not valid json").unwrap();
        assert!(read(&path).is_err());
        record_round_failure(&path, "after corrupt", 2000).unwrap();
        let st3 = read(&path).unwrap().unwrap();
        assert_eq!(st3.version, STATE_VERSION);
        assert!(st3.last.is_none());
        let rf3 = st3.round_failure.unwrap();
        assert_eq!(rf3.count, 1);
        assert_eq!(rf3.since, 2000);
        assert_eq!(rf3.time, 2000);

        let _ = fs::remove_dir_all(&dir);
    }
}
