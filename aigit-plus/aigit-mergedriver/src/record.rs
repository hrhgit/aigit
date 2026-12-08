//! 驱动每被叫一次记一行（数据目录下的 `mergedriver/log.jsonl`），`status` 从这里数。
//!
//! 同一份冲突（同一个文件、三边内容都一样）会被叫好几次：内核算两个改动之间的冲突、
//! 算和主干的冲突、落地时做候选，各合一次。所以每行带一个按内容算的 `key`，数的时候
//! 同一个 `key` 只算一次。只往后追加一行，几个驱动同时写也不互相盖掉。

use crate::git::{Repo, state_dir};
use crate::{Result, now};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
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

/// 带字节上限的追加：文件达到 `max_bytes` 时在排他锁下轮转到 `log.jsonl.1`。
pub fn append_with_limit(repo: &Repo, record: &Record, max_bytes: u64) -> Result<()> {
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(state_dir(repo))?;
    let path = log_path(repo);
    if max_bytes > 0 && fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() >= max_bytes) {
        rotate_log(repo, &path, max_bytes);
    }
    let line = format!("{}\n", record.to_json());
    let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
    // 一次写完一整行：追加模式下一次写入不会和别的进程的写入交错。
    f.write_all(line.as_bytes())?;
    Ok(())
}

/// 轮转 `log.jsonl` -> `log.jsonl.1`。拿不到锁或改名遇临时并发错误时静默跳过，
/// 下一次追加再试，不因此让合并失败。
fn rotate_log(repo: &Repo, path: &Path, max_bytes: u64) {
    let lock_path = state_dir(repo).join("log.lock");
    let Ok(lock) = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .open(lock_path)
    else {
        return;
    };
    if lock.try_lock().is_err() {
        return;
    }
    if !fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() >= max_bytes) {
        return;
    }
    let prev = rotated_log_path(repo);
    let _ = fs::remove_file(&prev);
    let _ = fs::rename(path, &prev);
}

/// 记下的每一行（先读上一代 `log.jsonl.1`，再读当前 `log.jsonl`），读不出来的行跳过。
pub fn read(repo: &Repo) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for path in [rotated_log_path(repo), log_path(repo)] {
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        out.extend(
            text.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(Value::is_object),
        );
    }
    Ok(out)
}

/// 按内容算的键：文件名和三边的内容（FNV-1a，64 位）。只用来认出同一份冲突：两边
/// 对调也是同一份（内核算两个改动之间的冲突时，哪个当我方不一定）。
pub fn key(path: &str, base: &[u8], ours: &[u8], theirs: &[u8]) -> String {
    let (one, two) = if ours <= theirs {
        (ours, theirs)
    } else {
        (theirs, ours)
    };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [path.as_bytes(), base, one, two] {
        for b in (part.len() as u64).to_le_bytes().iter().chain(part) {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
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
}
