//! 挂载点里的编号（inode）和原目录里的相对路径一一对应。和系统无关。
//!
//! 编号是这一层自己发的，按路径认：同一个路径一直是同一个号，改名时跟着走，删掉以后
//! 号还在（打开着的文件还能用），只是不再对应路径。以后加写时复制时，换的是“路径在哪
//! 一层”，这张表不用变。

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 原目录自己的编号，FUSE 规定是 1。
pub const ROOT: u64 = 1;

/// `lookups == 0` 的预分配提示节点（来自 `readdir`）最多留多少个。
/// 内核不会为未 `lookup` 过的目录项发 `forget`，必须设上限避免内存与 `rename` 扫描无界增长。
const MAX_HINTS: usize = 16_384;

#[derive(Debug)]
struct Node {
    /// 相对原目录的路径；删掉、被改名盖掉以后是 `None`。
    path: Option<PathBuf>,
    /// 内核手里还有几次引用，到 0 就忘掉（`readdir` 预分配的提示节点初始为 0）。
    lookups: u64,
    /// 最近一次作为 `lookups == 0` 提示节点被访问的序号（用于 LRU 淘汰）。
    hint_tick: u64,
}

#[derive(Debug)]
struct Inner {
    by_ino: HashMap<u64, Node>,
    by_path: HashMap<PathBuf, u64>,
    next: u64,
    hint_cap: usize,
    hint_count: usize,
    hint_tick: u64,
    hint_queue: VecDeque<(u64, u64)>,
}

/// 编号表。
#[derive(Debug)]
pub struct Nodes {
    inner: Mutex<Inner>,
}

impl Default for Nodes {
    fn default() -> Self {
        Self::with_hint_cap(MAX_HINTS)
    }
}

impl Nodes {
    /// 创建可自定义 `lookups == 0` 提示节点上限的编号表。
    pub(crate) fn with_hint_cap(hint_cap: usize) -> Self {
        let root = Node {
            path: Some(PathBuf::new()),
            lookups: u64::MAX,
            hint_tick: 0,
        };
        let inner = Inner {
            by_ino: HashMap::from([(ROOT, root)]),
            by_path: HashMap::from([(PathBuf::new(), ROOT)]),
            next: ROOT + 1,
            hint_cap,
            hint_count: 0,
            hint_tick: 0,
            hint_queue: VecDeque::new(),
        };
        Self {
            inner: Mutex::new(inner),
        }
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 编号对应的路径；不认得或者已经删掉时是 `None`。
    pub fn path(&self, ino: u64) -> Option<PathBuf> {
        self.lock().by_ino.get(&ino)?.path.clone()
    }

    /// 内核可能认得的 `path` 的编号；没发过号时是 `None`（不发新号）。
    pub fn known(&self, path: &Path) -> Option<u64> {
        self.lock().by_path.get(path).copied()
    }

    /// 取 `path` 对应的合成编号（没有就预分配一个，`lookups = 0`），不增加内核引用计数。
    /// 供 `readdir` 返回与 `lookup`/`getattr` 一致的 `d_ino == st_ino`。
    /// `lookups == 0` 节点受 `hint_cap` 上限约束，超出时按 LRU 淘汰最久未用的条目。
    pub fn ino_for(&self, path: &Path) -> u64 {
        let mut inner = self.lock();
        if let Some(&ino) = inner.by_path.get(path) {
            if inner.by_ino.get(&ino).is_some_and(|n| n.lookups == 0) {
                let tick = touch_hint(&mut inner, ino);
                if let Some(node) = inner.by_ino.get_mut(&ino) {
                    node.hint_tick = tick;
                }
                compact_hints(&mut inner);
            }
            return ino;
        }
        let ino = inner.next;
        inner.next += 1;
        if inner.hint_cap == 0 {
            return ino;
        }
        let tick = touch_hint(&mut inner, ino);
        let node = Node {
            path: Some(path.to_path_buf()),
            lookups: 0,
            hint_tick: tick,
        };
        inner.by_ino.insert(ino, node);
        inner.by_path.insert(path.to_path_buf(), ino);
        inner.hint_count += 1;
        evict_hints(&mut inner);
        ino
    }

    /// 内核找到了 `path`：给它编号（没有就发一个新的），引用加一。
    pub fn lookup(&self, path: &Path) -> u64 {
        let mut inner = self.lock();
        if let Some(&ino) = inner.by_path.get(path) {
            let was_hint = if let Some(node) = inner.by_ino.get_mut(&ino) {
                let was_hint = node.lookups == 0;
                node.lookups = node.lookups.saturating_add(1);
                was_hint
            } else {
                false
            };
            if was_hint {
                inner.hint_count -= 1;
            }
            return ino;
        }
        let ino = inner.next;
        inner.next += 1;
        let node = Node {
            path: Some(path.to_path_buf()),
            lookups: 1,
            hint_tick: 0,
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
        let was_hint = node.lookups == 0;
        node.lookups = node.lookups.saturating_sub(n);
        if node.lookups > 0 {
            return;
        }
        let path = node.path.take();
        inner.by_ino.remove(&ino);
        if was_hint {
            inner.hint_count -= 1;
        }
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

    /// 换下层时目录消失或类型突变：解绑 `path` 及其下面所有已知编号，避免新 lookup 复用旧编号。
    pub fn remove_subtree(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let mut inner = self.lock();
        let victims: Vec<PathBuf> = inner
            .by_path
            .keys()
            .filter(|p| p.starts_with(path))
            .cloned()
            .collect();
        for p in victims {
            remove_locked(&mut inner, &p);
        }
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
            if let Some(old_ino) = inner.by_path.insert(new.clone(), ino)
                && old_ino != ino
            {
                detach_ino_locked(&mut inner, old_ino);
            }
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
            if let Some(old_ino) = inner.by_path.insert(new.clone(), ino)
                && old_ino != ino
            {
                detach_ino_locked(&mut inner, old_ino);
            }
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
        let mut actual_hints = 0usize;
        for (&ino, node) in &inner.by_ino {
            if ino != ROOT && node.lookups == 0 {
                actual_hints += 1;
            }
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
        assert_eq!(actual_hints, inner.hint_count);
        assert!(
            inner.hint_count <= inner.hint_cap,
            "hint_count {} exceeded cap {}",
            inner.hint_count,
            inner.hint_cap
        );
        let q_limit = inner.hint_cap.saturating_mul(2).max(64);
        assert!(
            inner.hint_queue.len() <= q_limit,
            "hint_queue {} exceeded limit {q_limit}",
            inner.hint_queue.len()
        );
    }
}

fn touch_hint(inner: &mut Inner, ino: u64) -> u64 {
    inner.hint_tick = inner.hint_tick.wrapping_add(1);
    let tick = inner.hint_tick;
    inner.hint_queue.push_back((tick, ino));
    tick
}

fn compact_hints(inner: &mut Inner) {
    let limit = inner.hint_cap.saturating_mul(2).max(64);
    if inner.hint_queue.len() > limit {
        let by_ino = &inner.by_ino;
        inner.hint_queue.retain(|&(tick, ino)| {
            by_ino
                .get(&ino)
                .is_some_and(|n| n.lookups == 0 && n.hint_tick == tick)
        });
    }
}

fn evict_hints(inner: &mut Inner) {
    while inner.hint_count > inner.hint_cap {
        let Some((tick, ino)) = inner.hint_queue.pop_front() else {
            break;
        };
        let live_hint = inner
            .by_ino
            .get(&ino)
            .is_some_and(|n| n.lookups == 0 && n.hint_tick == tick);
        if !live_hint {
            continue;
        }
        if let Some(node) = inner.by_ino.remove(&ino) {
            inner.hint_count -= 1;
            if let Some(path) = node.path
                && inner.by_path.get(&path) == Some(&ino)
            {
                inner.by_path.remove(&path);
            }
        }
    }
    compact_hints(inner);
}

fn rebase(path: &Path, from: &Path, to: &Path) -> PathBuf {
    let rest = path.strip_prefix(from).unwrap_or(Path::new(""));
    if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    }
}

fn detach_ino_locked(inner: &mut Inner, ino: u64) {
    if let Some(node) = inner.by_ino.get_mut(&ino) {
        if node.lookups == 0 && ino != ROOT {
            inner.by_ino.remove(&ino);
            inner.hint_count -= 1;
        } else {
            node.path = None;
        }
    }
}

fn remove_locked(inner: &mut Inner, path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    if let Some(ino) = inner.by_path.remove(path) {
        detach_ino_locked(inner, ino);
    }
}

#[cfg(test)]
mod tests;
