//! 驱动每被叫一次记一行（数据目录下的 `mergedriver/log.jsonl`），`status` 从这里数。
//!
//! 同一份冲突（同一个文件、三边内容都一样）会被叫好几次：内核算两个改动之间的冲突、
//! 算和主干的冲突、落地时做候选，各合一次。所以每行带一个按内容算的 `key`，数的时候
//! 同一个 `key` 只算一次。只往后追加一行，几个驱动同时写也不互相盖掉。

use crate::git::{Repo, state_dir};
use crate::{Result, now};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;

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

/// 追加一行。仓库没有 aigit 的数据目录（没 `aigit init` 过）时不记。
pub fn append(repo: &Repo, record: &Record) -> Result<()> {
    if !repo.data_dir.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(state_dir(repo))?;
    let line = format!("{}\n", record.to_json());
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(repo))?;
    // 一次写完一整行：追加模式下一次写入不会和别的进程的写入交错。
    f.write_all(line.as_bytes())?;
    Ok(())
}

/// 记下的每一行，读不出来的行跳过。
pub fn read(repo: &Repo) -> Result<Vec<Value>> {
    let text = match fs::read_to_string(log_path(repo)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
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
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [path.as_bytes(), base, one, two] {
        for b in (part.len() as u64).to_le_bytes().iter().chain(part) {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{h:016x}")
}
