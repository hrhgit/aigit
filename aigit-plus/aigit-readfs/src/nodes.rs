//! 挂载点里的编号（inode）和原目录里的相对路径一一对应。和系统无关。
//!
//! 编号是这一层自己发的，按路径认：同一个路径一直是同一个号，改名时跟着走，删掉以后
//! 号还在（打开着的文件还能用），只是不再对应路径。以后加写时复制时，换的是“路径在哪
//! 一层”，这张表不用变。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 原目录自己的编号，FUSE 规定是 1。
pub const ROOT: u64 = 1;

#[derive(Debug)]
struct Node {
    /// 相对原目录的路径；删掉、被改名盖掉以后是 `None`。
    path: Option<PathBuf>,
    /// 内核手里还有几次引用，到 0 就忘掉。
    lookups: u64,
}

#[derive(Debug)]
struct Inner {
    by_ino: HashMap<u64, Node>,
    by_path: HashMap<PathBuf, u64>,
    next: u64,
}

/// 编号表。
#[derive(Debug)]
pub struct Nodes {
    inner: Mutex<Inner>,
}

impl Default for Nodes {
    fn default() -> Self {
        let root = Node {
            path: Some(PathBuf::new()),
            lookups: u64::MAX,
        };
        let inner = Inner {
            by_ino: HashMap::from([(ROOT, root)]),
            by_path: HashMap::from([(PathBuf::new(), ROOT)]),
            next: ROOT + 1,
        };
        Self {
            inner: Mutex::new(inner),
        }
    }
}

impl Nodes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 编号对应的路径；不认得或者已经删掉时是 `None`。
    pub fn path(&self, ino: u64) -> Option<PathBuf> {
        self.lock().by_ino.get(&ino)?.path.clone()
    }

    /// 内核找到了 `path`：给它编号（没有就发一个新的），引用加一。
    pub fn lookup(&self, path: &Path) -> u64 {
        let mut inner = self.lock();
        if let Some(&ino) = inner.by_path.get(path) {
            if let Some(node) = inner.by_ino.get_mut(&ino) {
                node.lookups = node.lookups.saturating_add(1);
            }
            return ino;
        }
        let ino = inner.next;
        inner.next += 1;
        let node = Node {
            path: Some(path.to_path_buf()),
            lookups: 1,
        };
        inner.by_ino.insert(ino, node);
        inner.by_path.insert(path.to_path_buf(), ino);
        ino
    }

    /// 内核放下了 `n` 次引用。
    pub fn forget(&self, ino: u64, n: u64) {
        if ino == ROOT {
            return;
        }
        let mut inner = self.lock();
        let Some(node) = inner.by_ino.get_mut(&ino) else {
            return;
        };
        node.lookups = node.lookups.saturating_sub(n);
        if node.lookups > 0 {
            return;
        }
        let path = node.path.take();
        inner.by_ino.remove(&ino);
        if let Some(path) = path
            && inner.by_path.get(&path) == Some(&ino)
        {
            inner.by_path.remove(&path);
        }
    }

    /// `path` 被删了：编号还留着给打开着的文件用，路径不再对它。
    pub fn remove(&self, path: &Path) {
        let mut inner = self.lock();
        if let Some(ino) = inner.by_path.remove(path)
            && let Some(node) = inner.by_ino.get_mut(&ino)
        {
            node.path = None;
        }
    }

    /// `from` 改名成了 `to`：它和它下面的编号都跟着走，原来在 `to` 的被盖掉。
    ///
    /// 要扫一遍认得的路径找 `from` 下面的，开销随内核手里的编号数增长；改名本来就少。
    pub fn rename(&self, from: &Path, to: &Path) {
        self.remove(to);
        let mut inner = self.lock();
        let moved: Vec<(PathBuf, u64)> = inner
            .by_path
            .iter()
            .filter(|(p, _)| p.starts_with(from))
            .map(|(p, &ino)| (p.clone(), ino))
            .collect();
        for (old, ino) in moved {
            let rest = old.strip_prefix(from).unwrap_or(Path::new(""));
            let new = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
            inner.by_path.remove(&old);
            inner.by_path.insert(new.clone(), ino);
            if let Some(node) = inner.by_ino.get_mut(&ino) {
                node.path = Some(new);
            }
        }
    }

    /// `a` 和 `b` 对调了（`RENAME_EXCHANGE`）。
    pub fn exchange(&self, a: &Path, b: &Path) {
        let tmp = Path::new("\0aigit-readfs-exchange");
        self.rename(a, tmp);
        self.rename(b, a);
        self.rename(tmp, b);
    }

    /// 内核手里有多少个编号。
    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().by_ino.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_path_same_number_until_forgotten() {
        let n = Nodes::default();
        let a = n.lookup(Path::new("a"));
        assert_eq!(n.lookup(Path::new("a")), a);
        assert_eq!(n.path(a).unwrap(), Path::new("a"));
        n.forget(a, 2);
        assert_eq!(n.path(a), None);
        assert_ne!(n.lookup(Path::new("a")), a);
    }

    #[test]
    fn rename_moves_children_and_hides_target() {
        let n = Nodes::default();
        let d = n.lookup(Path::new("d"));
        let f = n.lookup(Path::new("d/f"));
        let old = n.lookup(Path::new("e"));
        n.rename(Path::new("d"), Path::new("e"));
        assert_eq!(n.path(d).unwrap(), Path::new("e"));
        assert_eq!(n.path(f).unwrap(), Path::new("e/f"));
        assert_eq!(n.path(old), None);
        // 名字只是前缀相同的不跟着走。
        let other = n.lookup(Path::new("ee"));
        n.rename(Path::new("e"), Path::new("x"));
        assert_eq!(n.path(other).unwrap(), Path::new("ee"));
    }

    #[test]
    fn exchange_swaps_and_remove_detaches() {
        let n = Nodes::default();
        let a = n.lookup(Path::new("a"));
        let b = n.lookup(Path::new("b"));
        n.exchange(Path::new("a"), Path::new("b"));
        assert_eq!(n.path(a).unwrap(), Path::new("b"));
        assert_eq!(n.path(b).unwrap(), Path::new("a"));
        n.remove(Path::new("a"));
        assert_eq!(n.path(b), None);
        n.forget(b, 1);
        assert_eq!(n.len(), 2);
        n.forget(ROOT, 10);
        assert_eq!(n.path(ROOT).unwrap(), Path::new(""));
    }
}
