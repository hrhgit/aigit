//! 状态文件 `<数据目录>/disk/state.json`：只记算不出来的，原子写。

use crate::{Error, Result};
use aigit_plugin_kit::fsutil;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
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

/// 原子写入状态文件。
pub fn write(path: &Path, state: &State) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    fsutil::write_atomic(path, &bytes, true, false)?;
    Ok(())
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
}
