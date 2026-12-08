//! 缓存读写、mtime 刷新与 GC 节流的单元测试。

use super::gc::{GC_CHECK_INTERVAL, GC_STAMP_FILE, LAST_GC, maybe_gc, touch_stamp};
use super::{entry_path, gc, read, version_dir, write, write_tmp_with_retry};
use crate::model::{Def, DefKind, FileStatus, Lang, Ref, RefKind};
use crate::parse::FileAnalysis;
use std::fs::{self, OpenOptions};
use std::time::{Duration, SystemTime};

fn sample_analysis() -> FileAnalysis {
    FileAnalysis {
        status: FileStatus::Ok,
        reason: None,
        defs: vec![Def {
            name: "foo".into(),
            kind: DefKind::Fn,
            line: 1,
            signature: "pub fn foo()".into(),
            container: None,
        }],
        refs: vec![Ref {
            name: "bar".into(),
            kind: RefKind::Call,
            lines: vec![2],
            form: None,
            qualifier: None,
        }],
    }
}

#[test]
fn cache_roundtrip_and_invalidation() {
    let dir = std::env::temp_dir().join(format!("aigit-graph-cache-ut-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let blob = "0123456789abcdef0123456789abcdef01234567";
    let sample = sample_analysis();

    write(&dir, blob, Lang::Rust, 1, &sample).unwrap();
    assert_eq!(read(&dir, blob, Lang::Rust, 1), Some(sample.clone()));
    assert_eq!(read(&dir, blob, Lang::Rust, 2), None);
    assert_eq!(read(&dir, blob, Lang::Python, 1), None);

    // Truncated cache file returns None.
    let p = entry_path(&dir, blob, Lang::Rust, 1);
    let full = fs::read(&p).unwrap();
    fs::write(&p, &full[..full.len() / 2]).unwrap();
    assert_eq!(read(&dir, blob, Lang::Rust, 1), None);

    // Corrupted JSON returns None.
    fs::write(&p, b"{not valid json").unwrap();
    assert_eq!(read(&dir, blob, Lang::Rust, 1), None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gc_removes_stale_versions_legacy_layout_empty_and_overflow_while_keeping_shards() {
    let dir = std::env::temp_dir().join(format!("aigit-graph-cache-gc-ut-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let sample = sample_analysis();

    let b1 = "1111111111111111111111111111111111111111";
    let b2 = "2222222222222222222222222222222222222222";
    let b3 = "3333333333333333333333333333333333333333";
    let b4 = "4444444444444444444444444444444444444444";
    let b5 = "5555555555555555555555555555555555555555";
    write(&dir, b1, Lang::Rust, 1, &sample).unwrap(); // stale version dir v1 (< 2)
    write(&dir, b5, Lang::Rust, 5, &sample).unwrap(); // newer version dir v5 (> 2) must be kept!
    // 模拟旧版平铺缓存（v2 及以前），同样应被清理。
    let legacy = dir.join("aa").join("bb.rust.json");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::write(&legacy, b"{}").unwrap();

    write(&dir, b2, Lang::Rust, 2, &sample).unwrap();
    std::thread::sleep(Duration::from_millis(15));
    write(&dir, b3, Lang::Rust, 2, &sample).unwrap();
    // 0 字节损坏缓存文件。
    let empty_corrupt = entry_path(&dir, b4, Lang::Rust, 2);
    fs::create_dir_all(empty_corrupt.parent().unwrap()).unwrap();
    fs::write(&empty_corrupt, b"").unwrap();

    let stats = gc(&dir, 2, Duration::from_secs(3600), 1);
    assert_eq!(stats.removed_stale_version, 2, "{stats:?}");
    assert_eq!(stats.removed_corrupt, 1, "{stats:?}");
    assert_eq!(stats.removed_overflow, 1, "{stats:?}");
    assert_eq!(stats.kept, 1, "{stats:?}");
    assert!(read(&dir, b3, Lang::Rust, 2).is_some());
    assert!(read(&dir, b1, Lang::Rust, 1).is_none());
    assert!(
        read(&dir, b5, Lang::Rust, 5).is_some(),
        "older binary gc must never delete newer parser_version dir"
    );
    assert!(!version_dir(&dir, 1).exists());
    assert!(version_dir(&dir, 5).is_dir());
    assert!(!dir.join("aa").exists());
    // 当前版本已清空的分片目录必须保留，不与并发 write 竞争 ENOENT。
    assert!(
        version_dir(&dir, 2).join("22").is_dir(),
        "active shard dir should be kept"
    );
    assert!(
        version_dir(&dir, 2).join("44").is_dir(),
        "active shard dir should be kept"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_refreshes_old_mtime_to_prevent_expiry_cliff() {
    let dir =
        std::env::temp_dir().join(format!("aigit-graph-cache-mtime-ut-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let blob = "abcdef0123456789abcdef0123456789abcdef01";
    let sample = sample_analysis();
    write(&dir, blob, Lang::Rust, 3, &sample).unwrap();

    let path = entry_path(&dir, blob, Lang::Rust, 3);
    let old_time = SystemTime::now() - Duration::from_secs(3 * 86_400);
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(old_time)
        .unwrap();

    assert_eq!(read(&dir, blob, Lang::Rust, 3), Some(sample));
    let updated = fs::metadata(&path).unwrap().modified().unwrap();
    assert!(
        SystemTime::now()
            .duration_since(updated)
            .unwrap_or_default()
            < Duration::from_secs(60),
        "reading an old entry must refresh mtime"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn write_retries_when_parent_dir_removed_and_maybe_gc_respects_stamp() {
    let dir =
        std::env::temp_dir().join(format!("aigit-graph-cache-stamp-ut-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let blob = "deadbeef0123456789abcdef0123456789abcdef";
    let sample = sample_analysis();

    // 验证 write_tmp_with_retry 在父目录不存在时会自动重建并写入成功。
    let missing_parent = dir.join("v3").join("de");
    let tmp = missing_parent.join(".tmp.test");
    write_tmp_with_retry(&missing_parent, &tmp, b"ok").unwrap();
    assert_eq!(fs::read(&tmp).unwrap(), b"ok");
    let _ = fs::remove_file(&tmp);

    // 放入一个旧版本 v1 文件，但写入新鲜的 `.gc-stamp`：短命进程（或新 key）应受跨进程戳节流，不触发 GC。
    write(&dir, blob, Lang::Rust, 1, &sample).unwrap();
    let stamp = dir.join(GC_STAMP_FILE);
    touch_stamp(&stamp, SystemTime::now());
    maybe_gc(&dir, 3, blob);
    assert!(
        version_dir(&dir, 1).exists(),
        "fresh .gc-stamp must throttle cross-process GC"
    );

    // 把 `.gc-stamp` 改回过期并清掉进程内记录后，maybe_gc 应检测到 v1 目录并触发 GC 清理。
    let expired = SystemTime::now() - GC_CHECK_INTERVAL - Duration::from_secs(60);
    touch_stamp(&stamp, expired);
    if let Some(m) = LAST_GC.get()
        && let Ok(mut g) = m.lock()
    {
        g.remove(&(dir.clone(), 3));
    }
    maybe_gc(&dir, 3, blob);
    assert!(
        !version_dir(&dir, 1).exists(),
        "expired .gc-stamp must allow GC to clean stale v1 dir"
    );

    let _ = fs::remove_dir_all(&dir);
}
