//! 驱动每被叫一次记一行（数据目录下的 `mergedriver/log.jsonl`），`status` 从这里数。
//!
//! 同一份冲突（同一个文件、三边内容都一样）会被叫好几次：内核算两个改动之间的冲突、
//! 算和主干的冲突、落地时做候选，各合一次。所以每行带一个按内容算的 `key`，数的时候
//! 同一个 `key` 只算一次。只往后追加一行，几个驱动同时写也不互相盖掉。

use crate::git::{Repo, state_dir};
use crate::{Result, err, now};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 单个日志文件大小上限（1 MiB）：超过时轮转到 `log.jsonl.1`，只保留最近两份，
/// 保证磁盘占用与 `status` 读取耗时有上界。
pub const MAX_LOG_BYTES: u64 = 1 << 20;

/// 等日志锁的最长时间：单次轮转加一行追加只需微秒级；超时后降级返回 `busy`，
/// 驱动只发警告、绝不阻断合并，`status` 也不会被卡死。
const LOG_LOCK_TIMEOUT: Duration = Duration::from_millis(500);

/// 一次被叫的结果。
#[derive(Debug, Clone, Default)]
pub struct Record {
    pub path: String,
    pub key: String,
    /// 谁解掉的：`tool`、`inserts`，没解掉是 `None`。
    pub by: Option<&'static str>,
    /// 内置规则解掉的冲突块、留着的冲突块。
    pub solved: usize,
    pub left: usize,
    /// 二进制文件：不合，留给作者。
    pub binary: bool,
    /// 交给外部工具的结果：`(名字, merged | failed | missing, 它说的话)`。
    pub tool: Option<(String, &'static str, String)>,
}

impl Record {
    pub fn to_json(&self) -> Value {
        let mut fields = self.fields_without_time();
        fields["time"] = now().into();
        fields
    }

    fn fields_without_time(&self) -> Value {
        let tool = self
            .tool
            .as_ref()
            .map(|(name, result, said)| json!({"name": name, "result": result, "said": said}));
        json!({
            "path": self.path,
            "key": self.key,
            "by": self.by,
            "solved": self.solved,
            "left": self.left,
            "binary": self.binary,
            "tool": tool,
        })
    }
}

fn log_path(repo: &Repo) -> PathBuf {
    state_dir(repo).join("log.jsonl")
}

fn rotated_log_path(repo: &Repo) -> PathBuf {
    state_dir(repo).join("log.jsonl.1")
}

/// 追加一行。仓库没有 aigit 的数据目录（没 `aigit init` 过）时不记。
pub fn append(repo: &Repo, record: &Record) -> Result<()> {
    append_with_limit(repo, record, MAX_LOG_BYTES)
}

/// 带字节上限的追加：在 `log.lock` 排他锁下串行完成大小检查、轮转和单行追加，
/// 避免并发写进已轮转的旧文件或 Windows 共享冲突。
pub fn append_with_limit(repo: &Repo, record: &Record, max_bytes: u64) -> Result<()> {
    append_with_limit_and_timeout(repo, record, max_bytes, LOG_LOCK_TIMEOUT)
}

fn append_with_limit_and_timeout(
    repo: &Repo,
    record: &Record,
    max_bytes: u64,
    timeout: Duration,
) -> Result<()> {
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    let dir = state_dir(repo);
    fs::create_dir_all(&dir)?;
    let path = log_path(repo);
    // 锁外组装并转义字段，预留 time 的整数值（i64 最长 20 字节）、右括号和换行。
    let mut line = serde_json::to_vec(&record.fields_without_time())?;
    line.pop(); // 去掉对象末尾的 }
    line.extend_from_slice(b",\"time\":");
    line.reserve(22);

    let _lock = acquire_exclusive(&dir.join("log.lock"), timeout)?;
    if max_bytes > 0 && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= max_bytes) {
        let prev = rotated_log_path(repo);
        // 直接原子改名覆盖 `log.jsonl.1`（Unix rename 与 Windows MoveFileExW 均替换目标），
        // 不先删 `log.jsonl.1`，避免崩溃或改名遇并发错误时丢掉历史日志。
        let _ = fs::rename(&path, &prev);
    }
    // 按实际追加顺序取时，避免先准备好的一行等锁后带着较早的时间写到后面。
    write!(line, "{}", now())?;
    line.extend_from_slice(b"}\n");
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    f.write_all(&line)?;
    Ok(())
}

fn acquire_exclusive(lock_path: &Path, timeout: Duration) -> Result<File> {
    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    let deadline = Instant::now() + timeout;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return err("busy", "等待日志排他锁超时");
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn acquire_shared_if_exists(lock_path: &Path, timeout: Duration) -> Result<Option<File>> {
    let lock = match File::open(lock_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let deadline = Instant::now() + timeout;
    loop {
        match lock.try_lock_shared() {
            Ok(()) => return Ok(Some(lock)),
            Err(TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return err("busy", "等待日志共享锁超时");
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

fn read_log_text(path: &Path) -> std::io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn read_log_pair(rotated: &Path, active: &Path) -> std::io::Result<[String; 2]> {
    Ok([read_log_text(rotated)?, read_log_text(active)?])
}

/// 共享锁内按上一代、当前代的顺序取文本快照，释放锁后逐行解析，跳过无效行。
/// 纯只读：目录或锁文件不存在时不创建任何文件；首次无锁读后若出现锁文件（含无锁读遇 I/O 错误），
/// 改持共享锁重读两代日志，避免跨首次建锁轮转漏记录或读到撕裂快照。
pub fn read(repo: &Repo) -> Result<Vec<Value>> {
    read_with(repo, LOG_LOCK_TIMEOUT, || {})
}

fn read_with(repo: &Repo, timeout: Duration, after_rotated: impl FnOnce()) -> Result<Vec<Value>> {
    let dir = state_dir(repo);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let lock_path = dir.join("log.lock");
    let rotated = rotated_log_path(repo);
    let active = log_path(repo);
    let logs = if let Some(_lock) = acquire_shared_if_exists(&lock_path, timeout)? {
        read_log_pair(&rotated, &active)?
    } else {
        let prev = read_log_text(&rotated);
        after_rotated();
        let unlocked = prev.and_then(|p| read_log_text(&active).map(|c| [p, c]));
        if let Some(_lock) = acquire_shared_if_exists(&lock_path, timeout)? {
            read_log_pair(&rotated, &active)?
        } else {
            unlocked?
        }
    };
    Ok(logs
        .iter()
        .flat_map(|text| text.lines())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(Value::is_object)
        .collect())
}

/// 按内容算的键：文件名和三边的内容（FNV-1a，64 位）。只用来认出同一份冲突：两边
/// 对调也是同一份（内核算两个改动之间的冲突时，哪个当我方不一定）。
pub fn key(path: &str, base: &[u8], ours: &[u8], theirs: &[u8]) -> String {
    let (one, two) = if ours <= theirs {
        (ours, theirs)
    } else {
        (theirs, ours)
    };
    let mut h = aigit_plugin_kit::util::Fnv1a64::new();
    for part in [path.as_bytes(), base, one, two] {
        h.update(&(part.len() as u64).to_le_bytes()).update(part);
    }
    format!("{:016x}", h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn log_rotates_and_bounds_total_size() {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let root =
            std::env::temp_dir().join(format!("aigit-mergedriver-rot-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data_dir = root.join("aigit");
        fs::create_dir_all(&data_dir).unwrap();
        let repo = Repo {
            common_dir: root.clone(),
            data_dir,
            config_error: Some("config"),
        };

        for i in 0..30 {
            let rec = Record {
                path: format!("f{i}.txt"),
                key: format!("{i:016x}"),
                by: Some("inserts"),
                solved: 1,
                ..Record::default()
            };
            append_with_limit(&repo, &rec, 500).unwrap();
        }
        let active = fs::metadata(log_path(&repo)).unwrap().len();
        let prev = fs::metadata(rotated_log_path(&repo)).unwrap().len();
        assert!(active <= 800, "active log should stay bounded: {active}");
        assert!(prev <= 800, "rotated log should stay bounded: {prev}");

        let rows = read(&repo).unwrap();
        assert!(
            rows.len() < 30,
            "oldest generations must be pruned: {}",
            rows.len()
        );
        assert!(rows.len() >= 2, "recent generations must remain readable");
        assert_eq!(rows.last().unwrap()["path"], "f29.txt");

        let _ = fs::remove_dir_all(&root);
    }

    fn temp_repo(tag: &str) -> (PathBuf, Repo) {
        let n = SEQ.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "aigit-mergedriver-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let data_dir = root.join("aigit");
        fs::create_dir_all(&data_dir).unwrap();
        let repo = Repo {
            common_dir: root.clone(),
            data_dir,
            config_error: Some("config"),
        };
        (root, repo)
    }

    #[test]
    fn appended_line_preserves_escaped_fields_and_numeric_time() {
        let (root, repo) = temp_repo("escaped");
        let record = Record {
            path: "目录\\\"file\"\n".into(),
            tool: Some(("merge".into(), "failed", "}\n{\"time\":0}".into())),
            ..Record::default()
        };
        append(&repo, &record).unwrap();
        let text = fs::read_to_string(log_path(&repo)).unwrap();
        assert_eq!(text.lines().count(), 1);
        let row: Value = serde_json::from_str(&text).unwrap();
        assert!(row["time"].is_i64());
        let mut expected = record.to_json();
        expected["time"] = row["time"].clone();
        assert_eq!(row, expected);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_append_and_read_across_rotations_stay_ordered_and_consistent() {
        use std::sync::Barrier;

        const WRITERS: usize = 4;
        const READERS: usize = 2;
        const BATCH: usize = 10;
        // 这里验证轮转一致性，给整批竞争留足等待时间。持锁超时另有短时测试。
        const WAIT: Duration = Duration::from_secs(10);

        let (root, repo) = temp_repo("conc-rot");
        // 先落一条种子记录，保证并发读在任意时刻至少能看到记录。
        append_with_limit(
            &repo,
            &Record {
                path: "seed".into(),
                key: "seed".into(),
                by: Some("inserts"),
                solved: 1,
                ..Record::default()
            },
            400,
        )
        .unwrap();

        // 每批同时起跑，限制读者连续抢锁的次数，写者失败时读者也能自行退出。
        let repo = &repo;
        for first in (0..40).step_by(BATCH) {
            let start = &Barrier::new(WRITERS + READERS);
            std::thread::scope(|s| {
                for tid in 0..WRITERS {
                    s.spawn(move || {
                        start.wait();
                        for seq in first..first + BATCH {
                            let rec = sample_record(
                                &format!("w{tid}:{seq:04}"),
                                &format!("{tid:04x}{seq:012x}"),
                            );
                            append_with_limit_and_timeout(repo, &rec, 400, WAIT).unwrap();
                        }
                    });
                }
                for _ in 0..READERS {
                    s.spawn(move || {
                        start.wait();
                        for _ in 0..BATCH {
                            let rows = read_with(repo, WAIT, || {}).unwrap();
                            assert_ordered_snapshot(&rows);
                        }
                    });
                }
            });
            assert_ordered_snapshot(&read(repo).unwrap());
        }

        let _ = fs::remove_dir_all(&root);
    }

    fn assert_ordered_snapshot(rows: &[Value]) {
        use std::collections::HashMap;

        assert!(!rows.is_empty(), "轮转并发读不得出现空快照");
        // 同一写线程的记录跨 log.jsonl.1 -> log.jsonl 必须严格递增，不能倒序写回旧文件。
        let mut last_by_writer: HashMap<usize, usize> = HashMap::new();
        for row in rows {
            let path = row["path"].as_str().unwrap_or_default();
            if let Some((w, seq)) = path.split_once(':')
                && let Some(tid) = w.strip_prefix('w').and_then(|n| n.parse::<usize>().ok())
                && let Ok(seq) = seq.parse::<usize>()
            {
                if let Some(&prev) = last_by_writer.get(&tid) {
                    assert!(seq > prev, "写线程 {tid} 记录倒序：{prev} -> {seq}");
                }
                last_by_writer.insert(tid, seq);
            }
        }
    }

    #[test]
    fn held_log_lock_times_out_cleanly_and_read_is_side_effect_free() {
        let (root, repo) = temp_repo("lock-busy");
        // 未写过日志时 read 必须纯只读，不创建目录或锁文件。
        assert!(read(&repo).unwrap().is_empty());
        assert!(!state_dir(&repo).exists());

        fs::create_dir_all(state_dir(&repo)).unwrap();
        fs::write(rotated_log_path(&repo), "{}\ninvalid\n[]\n").unwrap();
        assert_eq!(read(&repo).unwrap(), [json!({})]);
        assert!(!state_dir(&repo).join("log.lock").exists());

        let lock_file = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(state_dir(&repo).join("log.lock"))
            .unwrap();
        lock_file.lock().unwrap();

        let err = append_with_limit_and_timeout(
            &repo,
            &Record {
                path: "a.txt".into(),
                key: "0001".into(),
                ..Record::default()
            },
            400,
            Duration::from_millis(30),
        )
        .unwrap_err();
        assert_eq!(err.code, "busy");
        drop(lock_file);

        let _ = fs::remove_dir_all(&root);
    }

    fn sample_record(path: &str, key: &str) -> Record {
        Record {
            path: path.into(),
            key: key.into(),
            by: Some("inserts"),
            solved: 1,
            ..Record::default()
        }
    }

    fn row_paths(rows: &[Value]) -> Vec<&str> {
        rows.iter().map(|r| r["path"].as_str().unwrap()).collect()
    }

    fn expect_recheck_busy(repo: &Repo) {
        let lock_path = state_dir(repo).join("log.lock");
        let mut held = None;
        let err = read_with(repo, Duration::from_millis(20), || {
            held = Some(acquire_exclusive(&lock_path, LOG_LOCK_TIMEOUT).unwrap());
        })
        .unwrap_err();
        assert_eq!(err.code, "busy");
        drop(held);
    }

    #[test]
    fn first_lock_rotation_race_and_locked_read_semantics() {
        let (root, repo) = temp_repo("first-lock-race");
        let dir = state_dir(&repo);
        fs::create_dir_all(&dir).unwrap();
        let g1 = sample_record("g1.txt", "0000000000000001");
        let g2 = sample_record("g2.txt", "0000000000000002");
        let g1_line = format!("{}\n", g1.to_json());
        assert!(g1_line.len() >= 50);
        fs::write(log_path(&repo), &g1_line).unwrap();

        // 无锁文件且无写者：读到现有记录，且不创建 log.lock。
        assert_eq!(row_paths(&read(&repo).unwrap()), ["g1.txt"]);
        assert!(!dir.join("log.lock").exists());

        // 读完上一代后由回调触发真实追加轮转（首次建锁、G1 -> .1、G2 -> 当前），复核须持锁重读。
        let rows = read_with(&repo, LOG_LOCK_TIMEOUT, || {
            append_with_limit(&repo, &g2, 50).unwrap();
        })
        .unwrap();
        assert_eq!(row_paths(&rows), ["g1.txt", "g2.txt"]);
        let prev = fs::read_to_string(rotated_log_path(&repo)).unwrap();
        let curr = fs::read_to_string(log_path(&repo)).unwrap();
        assert!(prev.contains("\"g1.txt\"") && curr.contains("\"g2.txt\""));
        assert!(dir.join("log.lock").is_file());

        // 已有锁时走共享锁路径：允许共享锁共存，排他锁持有时按超时返回 busy。
        let no_unlock = || panic!("已有锁时不应走无锁路径");
        let lock = File::options()
            .read(true)
            .write(true)
            .open(dir.join("log.lock"))
            .unwrap();
        lock.lock_shared().unwrap();
        let rows = read_with(&repo, Duration::from_millis(20), no_unlock).unwrap();
        assert_eq!(row_paths(&rows), ["g1.txt", "g2.txt"]);
        lock.unlock().unwrap();
        lock.lock().unwrap();
        let err = read_with(&repo, Duration::from_millis(20), no_unlock).unwrap_err();
        assert_eq!(err.code, "busy");
        drop(lock);

        // 无锁读期间若写者首次建锁并持排他锁，复核分支须真拿共享锁并按超时返回 busy。
        let (root2, repo2) = temp_repo("recheck-busy");
        fs::create_dir_all(state_dir(&repo2)).unwrap();
        fs::write(log_path(&repo2), &g1_line).unwrap();
        expect_recheck_busy(&repo2);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
    }

    #[test]
    fn unlocked_read_io_error_preserves_error_or_rereads_when_lock_appears() {
        let (root, repo) = temp_repo("unlocked-io-err");
        let dir = state_dir(&repo);
        // 把 log.jsonl.1 设成目录，令无锁读在各平台都确定触发 I/O 错误。
        fs::create_dir_all(rotated_log_path(&repo)).unwrap();
        assert_eq!(read(&repo).unwrap_err().code, "io");
        assert!(!dir.join("log.lock").exists());

        let g1 = sample_record("g1.txt", "0000000000000011");
        let g2 = sample_record("g2.txt", "0000000000000012");
        let rows = read_with(&repo, LOG_LOCK_TIMEOUT, || {
            fs::remove_dir(rotated_log_path(&repo)).unwrap();
            append_with_limit(&repo, &g1, 50).unwrap();
            append_with_limit(&repo, &g2, 50).unwrap();
        })
        .unwrap();
        assert_eq!(row_paths(&rows), ["g1.txt", "g2.txt"]);

        // 当前代遇 I/O 错误时：无锁保留 io 且不建锁；期间建锁并忙返回 busy；有锁仍报 io。
        let (root2, repo2) = temp_repo("active-io-err");
        fs::create_dir_all(log_path(&repo2)).unwrap();
        assert_eq!(read(&repo2).unwrap_err().code, "io");
        assert!(!state_dir(&repo2).join("log.lock").exists());
        expect_recheck_busy(&repo2);
        let err = read_with(&repo2, LOG_LOCK_TIMEOUT, || {
            panic!("已有锁时不应走无锁路径");
        })
        .unwrap_err();
        assert_eq!(err.code, "io");

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
    }

    #[test]
    fn failed_rotation_preserves_existing_rotated_log_target() {
        let (root, repo) = temp_repo("rot-keep");
        let dir = state_dir(&repo);
        fs::create_dir_all(&dir).unwrap();
        // 把 log.jsonl.1 设成非空目录，令 fs::rename 确定失败；验证不会提前删除旧目标，且追加仍成功。
        let prev = rotated_log_path(&repo);
        fs::create_dir_all(&prev).unwrap();
        fs::write(prev.join("keep"), "sentinel").unwrap();
        fs::write(log_path(&repo), "x".repeat(600)).unwrap();

        append_with_limit(
            &repo,
            &Record {
                path: "after.txt".into(),
                key: "abcd".into(),
                by: Some("inserts"),
                solved: 1,
                ..Record::default()
            },
            400,
        )
        .unwrap();
        assert!(prev.join("keep").is_file(), "轮转失败不得提前删掉旧目标");
        let content = fs::read_to_string(log_path(&repo)).unwrap();
        assert!(content.contains("\"path\":\"after.txt\""), "{content}");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn key_pins_pre_migration_fnv_values_and_side_symmetry() {
        assert_eq!(
            key("src/lib.rs", b"a\n", b"a\nb\n", b"a\nc\n"),
            "9d2a64e8d1c61370"
        );
        assert_eq!(
            key("src/lib.rs", b"a\n", b"a\nc\n", b"a\nb\n"),
            "9d2a64e8d1c61370"
        );
        assert_eq!(key("empty.txt", b"", b"", b""), "e3d03c4443a85c5b");
        assert_eq!(
            key("dir/sub/f.txt", b"base", b"ours", b"theirs"),
            "3c7c81b2e769bb50"
        );
    }
}
