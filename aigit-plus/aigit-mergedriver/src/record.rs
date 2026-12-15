//! 驱动每被叫一次记一行（数据目录下的 `mergedriver/log.jsonl`），`status` 从这里数。
//!
//! 同一份冲突（同一个文件、三边内容都一样）会被叫好几次：内核算两个改动之间的冲突、
//! 算和主干的冲突、落地时做候选，各合一次。所以每行带一个按内容算的 `key`，数的时候
//! 同一个 `key` 只算一次。只往后追加一行，几个驱动同时写也不互相盖掉。

use crate::git::{Repo, state_dir};
use crate::{Result, now};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

/// 单个日志文件大小上限（1 MiB）：超过时轮转到 `log.jsonl.1`，只保留最近两份，
/// 保证磁盘占用与 `status` 读取耗时有上界。
pub const MAX_LOG_BYTES: u64 = 1 << 20;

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
        let tool = self
            .tool
            .as_ref()
            .map(|(name, result, said)| json!({"name": name, "result": result, "said": said}));
        json!({
            "time": now(),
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
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    let dir = state_dir(repo);
    fs::create_dir_all(&dir)?;
    let path = log_path(repo);

    let lock = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("log.lock"))?;
    lock.lock()?;
    if max_bytes > 0 && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= max_bytes) {
        // 直接原子改名覆盖 `log.jsonl.1`，不先删旧文件，避免改名失败时丢失历史。
        let _ = fs::rename(&path, rotated_log_path(repo));
    }
    let mut line = serde_json::to_vec(&record.to_json())?;
    line.push(b'\n');
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    f.write_all(&line)?;
    Ok(())
}

fn read_log_text(path: &Path) -> std::io::Result<String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

/// 按上一代、当前代的顺序读取文本快照，释放共享锁后再逐行解析，跳过无效行。
/// 纯只读：目录或锁文件不存在时不创建任何文件。
pub fn read(repo: &Repo) -> Result<Vec<Value>> {
    let dir = state_dir(repo);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let _lock = match File::open(dir.join("log.lock")) {
        Ok(f) => {
            f.lock_shared()?;
            Some(f)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let logs = [
        read_log_text(&rotated_log_path(repo))?,
        read_log_text(&log_path(repo))?,
    ];
    drop(_lock);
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
    use std::collections::HashMap;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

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

    fn sample_record(path: &str, key: &str) -> Record {
        Record {
            path: path.into(),
            key: key.into(),
            by: Some("inserts"),
            solved: 1,
            ..Record::default()
        }
    }

    #[test]
    fn log_rotates_and_bounds_total_size() {
        let (root, repo) = temp_repo("rot");
        for i in 0..30 {
            append_with_limit(
                &repo,
                &sample_record(&format!("f{i}.txt"), &format!("{i:016x}")),
                500,
            )
            .unwrap();
        }
        let active = fs::metadata(log_path(&repo)).unwrap().len();
        let prev = fs::metadata(rotated_log_path(&repo)).unwrap().len();
        assert!(active <= 800, "active log should stay bounded: {active}");
        assert!(prev <= 800, "rotated log should stay bounded: {prev}");

        let rows = read(&repo).unwrap();
        assert!(rows.len() < 30 && rows.len() >= 2, "len={}", rows.len());
        assert_eq!(rows.last().unwrap()["path"], "f29.txt");
        let _ = fs::remove_dir_all(&root);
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
        const WRITERS: usize = 4;
        const READERS: usize = 2;
        const BATCH: usize = 10;

        let (root, repo) = temp_repo("conc-rot");
        append_with_limit(&repo, &sample_record("seed", "seed"), 400).unwrap();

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
                            append_with_limit(repo, &rec, 400).unwrap();
                        }
                    });
                }
                for _ in 0..READERS {
                    s.spawn(move || {
                        start.wait();
                        for _ in 0..BATCH {
                            assert_ordered_snapshot(&read(repo).unwrap());
                        }
                    });
                }
            });
            assert_ordered_snapshot(&read(repo).unwrap());
        }
        let _ = fs::remove_dir_all(&root);
    }

    fn assert_ordered_snapshot(rows: &[Value]) {
        assert!(!rows.is_empty(), "轮转并发读不得出现空快照");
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
    fn read_is_side_effect_free_and_skips_invalid_lines() {
        let (root, repo) = temp_repo("readonly");
        assert!(read(&repo).unwrap().is_empty());
        assert!(!state_dir(&repo).exists());

        fs::create_dir_all(state_dir(&repo)).unwrap();
        fs::write(rotated_log_path(&repo), "{}\ninvalid\n[]\n").unwrap();
        assert_eq!(read(&repo).unwrap(), [json!({})]);
        assert!(!state_dir(&repo).join("log.lock").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_rotation_preserves_existing_rotated_log_target() {
        let (root, repo) = temp_repo("rot-keep");
        let dir = state_dir(&repo);
        fs::create_dir_all(&dir).unwrap();
        let prev = rotated_log_path(&repo);
        fs::create_dir_all(&prev).unwrap();
        fs::write(prev.join("keep"), "sentinel").unwrap();
        fs::write(log_path(&repo), "x".repeat(600)).unwrap();

        append_with_limit(&repo, &sample_record("after.txt", "abcd"), 400).unwrap();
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
