//! 记录：经过挂载点碰过哪些文件。和系统无关。

use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;

/// 一次挂载里碰过的文件，路径相对原目录、用 `/` 分隔，原目录自己写成 `.`。
///
/// 一个文件可以同时在几组里（比如先读后写）。不是 UTF-8 的路径按 `to_string_lossy` 记。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Record {
    /// 打开来读过的文件（只读或读写打开）。
    pub read: BTreeSet<String>,
    /// 写过的：打开来写、新建、截断、改权限或时间、删、改名的两头、建链接。
    pub written: BTreeSet<String>,
    /// 查过属性（存在、大小、修改时间）的文件，不管打没打开。构建工具靠这个判断要不要重编，
    /// 缓存命中时源码只在这里、不在 `read` 里。
    pub stat: BTreeSet<String>,
    /// 找过、但不存在的路径。以后出现了，结果可能就不一样（比如编译器挨个试模块文件）。
    pub missing: BTreeSet<String>,
    /// 列过内容的目录。里面加了、少了文件，结果可能就不一样（比如按通配找测试）。
    pub listed: BTreeSet<String>,
}

/// 哪一组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Read,
    Written,
    Stat,
    Missing,
    Listed,
}

impl Record {
    /// 某一组。
    pub fn set(&self, kind: Kind) -> &BTreeSet<String> {
        match kind {
            Kind::Read => &self.read,
            Kind::Written => &self.written,
            Kind::Stat => &self.stat,
            Kind::Missing => &self.missing,
            Kind::Listed => &self.listed,
        }
    }

    fn set_mut(&mut self, kind: Kind) -> &mut BTreeSet<String> {
        match kind {
            Kind::Read => &mut self.read,
            Kind::Written => &mut self.written,
            Kind::Stat => &mut self.stat,
            Kind::Missing => &mut self.missing,
            Kind::Listed => &mut self.listed,
        }
    }
}

/// 挂着的时候边跑边记，几个线程一起写。
#[derive(Debug, Default)]
pub struct Recorder {
    inner: Mutex<Record>,
}

impl Recorder {
    /// 记一笔。`rel` 相对原目录，空路径就是原目录自己。
    pub fn note(&self, kind: Kind, rel: &Path) {
        if let Some(k) = fast_key(rel) {
            let mut record = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let set = record.set_mut(kind);
            // 同一个文件反复碰，绝大多数时候已经在里面：借用 `&str` 判重，命中时零分配。
            if !set.contains(k) {
                set.insert(k.to_string());
            }
            return;
        }
        let k = key(rel);
        let mut record = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let set = record.set_mut(kind);
        if !set.contains(&k) {
            set.insert(k);
        }
    }

    /// 到现在为止的记录。
    pub fn snapshot(&self) -> Record {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// 常见的规整相对 UTF-8 路径直接借用 `&str`，不分配 `String`；其余路径退回 [`key`]。
fn fast_key(rel: &Path) -> Option<&str> {
    let s = rel.to_str()?;
    if s.is_empty() {
        return Some(".");
    }
    if !s.starts_with('/')
        && !s.ends_with('/')
        && !s.contains('\\')
        && !s.contains("//")
        && s.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
    {
        Some(s)
    } else {
        None
    }
}

/// 路径写成记录里的样子。
pub fn key(rel: &Path) -> String {
    let mut out = String::new();
    for part in rel.components() {
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(&part.as_os_str().to_string_lossy());
    }
    if out.is_empty() { ".".into() } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_use_slashes_and_dot_for_root() {
        assert_eq!(key(Path::new("")), ".");
        assert_eq!(key(&Path::new("a").join("b").join("c.rs")), "a/b/c.rs");
    }

    #[test]
    fn notes_land_in_their_set_once() {
        let r = Recorder::default();
        r.note(Kind::Read, Path::new("a"));
        r.note(Kind::Read, Path::new("a"));
        r.note(Kind::Written, Path::new("a"));
        r.note(Kind::Missing, Path::new("b"));
        let snap = r.snapshot();
        assert_eq!(snap.read.len(), 1);
        assert!(snap.set(Kind::Written).contains("a"));
        assert!(snap.missing.contains("b"));
        assert!(snap.stat.is_empty() && snap.listed.is_empty());
    }

    #[test]
    fn fast_key_borrows_normal_paths_and_matches_key() {
        assert_eq!(fast_key(Path::new("")), Some("."));
        assert_eq!(
            fast_key(Path::new("src/linux/fs.rs")),
            Some("src/linux/fs.rs")
        );
        assert_eq!(fast_key(Path::new("./a/b")), None);
        assert_eq!(fast_key(Path::new("a//b")), None);
        assert_eq!(fast_key(Path::new("/abs")), None);
        let r = Recorder::default();
        r.note(Kind::Stat, Path::new(""));
        r.note(Kind::Stat, Path::new("x//y"));
        r.note(Kind::Stat, Path::new("./z"));
        let snap = r.snapshot();
        assert!(snap.stat.contains("."));
        assert!(snap.stat.contains("x/y"));
        assert!(snap.stat.contains(&key(Path::new("./z"))));
    }
}
