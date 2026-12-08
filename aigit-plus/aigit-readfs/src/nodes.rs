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

    /// `from` 改名成了 `to`：单次持锁原子解绑 `to`（及其子树）并搬移 `from` 及其子树，避免并发锁间隙。
    ///
    /// 要扫一遍认得的路径找 `from` 和 `to` 下面的，开销随内核手里的编号数增长；改名本来就少。
    pub fn rename(&self, from: &Path, to: &Path) {
        // 同路径、空路径（根）、祖先/后代关系在目录树里都不合法或无操作；直接返回不破坏表。
        if from.starts_with(to) || to.starts_with(from) {
            return;
        }
        let mut inner = self.lock();
        let mut overwritten = Vec::new();
        let mut moved = Vec::new();
        for (p, &ino) in &inner.by_path {
            if p.starts_with(to) {
                overwritten.push(p.clone());
            } else if p.starts_with(from) {
                moved.push((p.clone(), rebase(p, from, to), ino));
            }
        }
        for old in overwritten {
            remove_locked(&mut inner, &old);
        }
        for (old, _, _) in &moved {
            inner.by_path.remove(old);
        }
        for (_, new, ino) in moved {
            inner.by_path.insert(new.clone(), ino);
            if let Some(node) = inner.by_ino.get_mut(&ino) {
                node.path = Some(new);
            }
        }
    }

    /// `a` 和 `b` 对调了（`RENAME_EXCHANGE`）：单次持锁原子互换两棵子树，不用共享临时路径。
    pub fn exchange(&self, a: &Path, b: &Path) {
        // 同路径、空路径（根）或祖先/后代之间不能对调子树；直接返回，保持双向映射不变。
        if a.starts_with(b) || b.starts_with(a) {
            return;
        }
        let mut inner = self.lock();
        let mut moved = Vec::new();
        for (p, &ino) in &inner.by_path {
            if p.starts_with(a) {
                moved.push((p.clone(), rebase(p, a, b), ino));
            } else if p.starts_with(b) {
                moved.push((p.clone(), rebase(p, b, a), ino));
            }
        }
        for (old, _, _) in &moved {
            inner.by_path.remove(old);
        }
        for (_, new, ino) in moved {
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

    /// 检查 `by_ino` 和 `by_path` 的双向对应、根节点和引用计数没有被破坏。
    #[cfg(test)]
    fn assert_invariants(&self) {
        let inner = self.lock();
        let root = inner.by_ino.get(&ROOT).expect("ROOT missing from by_ino");
        assert_eq!(root.path.as_deref(), Some(Path::new("")));
        assert_eq!(inner.by_path.get(Path::new("")), Some(&ROOT));

        for (path, &ino) in &inner.by_path {
            assert!(
                !path.to_string_lossy().contains('\0'),
                "sentinel path leaked: {path:?}"
            );
            let node = inner
                .by_ino
                .get(&ino)
                .unwrap_or_else(|| panic!("by_path[{path:?}]={ino} missing from by_ino"));
            assert_eq!(
                node.path.as_deref(),
                Some(path.as_path()),
                "bijection mismatch for ino {ino}"
            );
        }

        let mut mapped = 0usize;
        for (&ino, node) in &inner.by_ino {
            if ino != ROOT && node.path.is_none() {
                assert!(
                    node.lookups > 0,
                    "detached node {ino} leaked with 0 lookups"
                );
            }
            if let Some(path) = &node.path {
                mapped += 1;
                assert_eq!(
                    inner.by_path.get(path),
                    Some(&ino),
                    "by_ino[{ino}] points to {path:?}, but by_path has {:?}",
                    inner.by_path.get(path)
                );
            }
        }
        assert_eq!(mapped, inner.by_path.len());
    }
}

fn rebase(path: &Path, from: &Path, to: &Path) -> PathBuf {
    let rest = path.strip_prefix(from).unwrap_or(Path::new(""));
    if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    }
}

fn remove_locked(inner: &mut Inner, path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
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

#[cfg(test)]
mod tests;
