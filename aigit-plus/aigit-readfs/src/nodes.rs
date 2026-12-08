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

    /// 取 `path` 对应的合成编号（没有就预分配一个，`lookups = 0`），不增加内核引用计数。
    /// 供 `readdir` 返回与 `lookup`/`getattr` 一致的 `d_ino == st_ino`。
    pub fn ino_for(&self, path: &Path) -> u64 {
        let mut inner = self.lock();
        if let Some(&ino) = inner.by_path.get(path) {
            return ino;
        }
        let ino = inner.next;
        inner.next += 1;
        let node = Node {
            path: Some(path.to_path_buf()),
            lookups: 0,
        };
        inner.by_ino.insert(ino, node);
        inner.by_path.insert(path.to_path_buf(), ino);
        ino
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

    /// `path` 被删了：内核还有引用时编号留着给打开着的文件用，路径不再对它；引用为 0 时直接回收。
    pub fn remove(&self, path: &Path) {
        let mut inner = self.lock();
        remove_locked(&mut inner, path);
    }

    /// `from` 改名成了 `to`：单次持锁原子移除 `to` 并搬移 `from` 及其子树，避免并发锁间隙。
    pub fn rename(&self, from: &Path, to: &Path) {
        if from == to {
            return;
        }
        let mut inner = self.lock();
        remove_locked(&mut inner, to);
        let moved: Vec<(PathBuf, u64)> = inner
            .by_path
            .iter()
            .filter(|(p, _)| p.starts_with(from))
            .map(|(p, &ino)| (p.clone(), ino))
            .collect();
        for (old, _) in &moved {
            inner.by_path.remove(old);
        }
        for (old, ino) in moved {
            let new = remap_prefix(&old, from, to);
            inner.by_path.insert(new.clone(), ino);
            if let Some(node) = inner.by_ino.get_mut(&ino) {
                node.path = Some(new);
            }
        }
    }

    /// `a` 和 `b` 对调了（`RENAME_EXCHANGE`）：单次持锁原子互换两棵子树，不用共享临时路径。
    pub fn exchange(&self, a: &Path, b: &Path) {
        if a == b {
            return;
        }
        let mut inner = self.lock();
        let from_a: Vec<(PathBuf, u64)> = inner
            .by_path
            .iter()
            .filter(|(p, _)| p.starts_with(a))
            .map(|(p, &ino)| (p.clone(), ino))
            .collect();
        let from_b: Vec<(PathBuf, u64)> = inner
            .by_path
            .iter()
            .filter(|(p, _)| p.starts_with(b))
            .map(|(p, &ino)| (p.clone(), ino))
            .collect();
        for (old, _) in from_a.iter().chain(from_b.iter()) {
            inner.by_path.remove(old);
        }
        for (old, ino) in from_a {
            let new = remap_prefix(&old, a, b);
            inner.by_path.insert(new.clone(), ino);
            if let Some(node) = inner.by_ino.get_mut(&ino) {
                node.path = Some(new);
            }
        }
        for (old, ino) in from_b {
            let new = remap_prefix(&old, b, a);
            inner.by_path.insert(new.clone(), ino);
            if let Some(node) = inner.by_ino.get_mut(&ino) {
                node.path = Some(new);
            }
        }
    }

    /// 内核手里有多少个编号。
    #[cfg(test)]
    fn len(&self) -> usize {
        self.lock().by_ino.len()
    }
}

fn remove_locked(inner: &mut Inner, path: &Path) {
    if let Some(ino) = inner.by_path.remove(path)
        && let Some(node) = inner.by_ino.get_mut(&ino)
    {
        if node.lookups == 0 && ino != ROOT {
            inner.by_ino.remove(&ino);
        } else {
            node.path = None;
        }
    }
}

fn remap_prefix(old: &Path, from: &Path, to: &Path) -> PathBuf {
    let rest = old.strip_prefix(from).unwrap_or(Path::new(""));
    if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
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

    #[test]
    fn ino_for_matches_lookup_without_bumping_refcount() {
        let n = Nodes::default();
        let hinted = n.ino_for(Path::new("sub/a.txt"));
        assert_eq!(n.lookup(Path::new("sub/a.txt")), hinted);
        // 只有一次 lookup，forget(1) 后应正常释放。
        n.forget(hinted, 1);
        assert_eq!(n.path(hinted), None);
        assert_eq!(n.len(), 1);
    }

    #[test]
    fn concurrent_exchange_has_no_shared_sentinel_race() {
        use std::sync::Arc;
        let n = Arc::new(Nodes::default());
        let a1 = n.lookup(Path::new("dir1/a"));
        let b1 = n.lookup(Path::new("dir1/b"));
        let a2 = n.lookup(Path::new("dir2/a"));
        let b2 = n.lookup(Path::new("dir2/b"));
        std::thread::scope(|s| {
            let n1 = Arc::clone(&n);
            let n2 = Arc::clone(&n);
            s.spawn(move || {
                for _ in 0..200 {
                    n1.exchange(Path::new("dir1/a"), Path::new("dir1/b"));
                }
            });
            s.spawn(move || {
                for _ in 0..200 {
                    n2.exchange(Path::new("dir2/a"), Path::new("dir2/b"));
                }
            });
        });
        // 偶数次互换回到原位，且四条路径都完好无损。
        assert_eq!(n.path(a1).as_deref(), Some(Path::new("dir1/a")));
        assert_eq!(n.path(b1).as_deref(), Some(Path::new("dir1/b")));
        assert_eq!(n.path(a2).as_deref(), Some(Path::new("dir2/a")));
        assert_eq!(n.path(b2).as_deref(), Some(Path::new("dir2/b")));
    }
}
