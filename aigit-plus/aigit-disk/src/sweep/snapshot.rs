//! 锁外量缓存。只用旧测量留东西，允许删除的依据须在锁内经已钉住目录句柄重取。

use crate::config::Config;
use crate::find::{self, CacheCandidate, CacheScope, CacheWhy};
use crate::inuse;
use crate::measure::{self, MeasuredCache, TreeStats};
use crate::remove::{EntryStamp, VerifiedTree, capture_entry_stamp};
use crate::{Repo, Result, err, now};
use aigit_plugin_kit::platform::{self, DirFd, DirStat, EntryType, FileIdentity};
use aigit_plugin_kit::{fsutil, git};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Eq)]
struct GitFileGuard {
    wt_path: PathBuf,
    wt_ids: Vec<FileIdentity>,
    dot_git_stamp: EntryStamp,
    admin_path: PathBuf,
    admin_ids: Vec<FileIdentity>,
    gitdir_stamp: Option<EntryStamp>,
    check_unlocked: bool,
}

#[derive(Clone, PartialEq, Eq)]
enum WorktreeGuard {
    MainDir {
        dot_git: PathBuf,
        ids: Vec<FileIdentity>,
    },
    GitFile(Box<GitFileGuard>),
}

impl WorktreeGuard {
    fn capture(wt_path: &Path, common_dir: &Path) -> Option<Self> {
        let (wt_fd, wt_ids) = DirFd::open_absolute(wt_path).ok()?;
        let st = wt_fd.stat_entry(OsStr::new(".git")).ok()?;
        if st.kind == EntryType::Dir {
            let dot_git = wt_path.join(".git");
            let (_, ids) = DirFd::open_absolute(&dot_git).ok()?;
            let (_, common_ids) = DirFd::open_absolute(common_dir).ok()?;
            return (ids.last() == common_ids.last()).then_some(Self::MainDir { dot_git, ids });
        }
        if st.kind != EntryType::File {
            return None;
        }
        let dot_git_stamp = capture_entry_stamp(&wt_fd, OsStr::new(".git"))?;
        let dirs = git::discover_dirs(wt_path, false).ok()?;
        if dirs.common_dir != common_dir || dirs.worktree.as_deref() != Some(wt_path) {
            return None;
        }
        let (admin_fd, admin_ids) = DirFd::open_absolute(&dirs.git_dir).ok()?;
        let is_linked = dirs.git_dir != dirs.common_dir;
        let gitdir_stamp = if is_linked {
            if !crate::prune_guard::verify_exact_worktree_in_repo(
                common_dir,
                wt_path,
                &dirs.git_dir,
            ) {
                return None;
            }
            if !admin_fd
                .stat_entry(OsStr::new("locked"))
                .is_err_and(|e| e.kind() == ErrorKind::NotFound)
            {
                return None;
            }
            Some(capture_entry_stamp(&admin_fd, OsStr::new("gitdir"))?)
        } else {
            None
        };
        Some(Self::GitFile(Box::new(GitFileGuard {
            wt_path: wt_path.to_path_buf(),
            wt_ids,
            dot_git_stamp,
            admin_path: dirs.git_dir,
            admin_ids,
            gitdir_stamp,
            check_unlocked: is_linked,
        })))
    }

    fn matches_now(&self) -> bool {
        match self {
            Self::MainDir { dot_git, ids } => {
                DirFd::open_absolute(dot_git).is_ok_and(|(_, cur)| cur == *ids)
            }
            Self::GitFile(g) => {
                let Ok((wt_fd, wt_ids)) = DirFd::open_absolute(&g.wt_path) else {
                    return false;
                };
                if wt_ids != g.wt_ids
                    || capture_entry_stamp(&wt_fd, OsStr::new(".git")).as_ref()
                        != Some(&g.dot_git_stamp)
                {
                    return false;
                }
                let Ok((admin_fd, admin_ids)) = DirFd::open_absolute(&g.admin_path) else {
                    return false;
                };
                if admin_ids != g.admin_ids {
                    return false;
                }
                if let Some(gs) = &g.gitdir_stamp
                    && capture_entry_stamp(&admin_fd, OsStr::new("gitdir")).as_ref() != Some(gs)
                {
                    return false;
                }
                !g.check_unlocked
                    || admin_fd
                        .stat_entry(OsStr::new("locked"))
                        .is_err_and(|e| e.kind() == ErrorKind::NotFound)
            }
        }
    }
}

pub(super) fn has_cachedir_tag_in_dir(dir_fd: &DirFd) -> bool {
    let Ok(mut file) = dir_fd.open_file_ro(OsStr::new("CACHEDIR.TAG")) else {
        return false;
    };
    let mut buf = [0u8; find::CACHEDIR_TAG_SIGNATURE.len()];
    file.read_exact(&mut buf).is_ok() && buf == find::CACHEDIR_TAG_SIGNATURE
}

struct TreeAccumulator {
    hasher: DefaultHasher,
}

impl TreeAccumulator {
    fn new() -> Self {
        Self {
            hasher: DefaultHasher::new(),
        }
    }

    fn observe(&mut self, rel: &Path, stat: &DirStat, link_target: Option<&Path>) {
        rel.hash(&mut self.hasher);
        stat.kind.hash(&mut self.hasher);
        link_target.hash(&mut self.hasher);
        self.hasher.write_u64(stat.dev);
        self.hasher.write_u64(stat.ino);
        self.hasher.write_u64(stat.len);
        self.hasher.write_i64(stat.mtime_secs);
        self.hasher.write_i64(stat.mtime_nsec);
        // 缓存根目录改名进 staging/ 时内核会更新根目录自身的 ctime，不改其 mtime，
        // 也不改内部条目；因此只对非根条目纳入 ctime，防止同大小同 mtime 替换漏判。
        if !rel.as_os_str().is_empty() {
            self.hasher.write_i64(stat.ctime_secs);
            self.hasher.write_i64(stat.ctime_nsec);
        }
    }

    fn finish(self) -> u64 {
        self.hasher.finish()
    }
}

struct TreeMeasure {
    acc: TreeAccumulator,
    stats: TreeStats,
    seen: HashSet<(u64, u64)>,
    written: i64,
    first: bool,
}

impl TreeMeasure {
    fn new() -> Self {
        Self {
            acc: TreeAccumulator::new(),
            stats: TreeStats::default(),
            seen: HashSet::new(),
            written: 0,
            first: true,
        }
    }

    fn observe(&mut self, rel: &Path, stat: &DirStat, link_target: Option<&Path>) {
        self.acc.observe(rel, stat, link_target);
        if self.first {
            self.written = stat.mtime_secs;
            self.first = false;
            return;
        }
        self.written = self.written.max(stat.mtime_secs);
        if stat.kind != EntryType::Dir {
            self.stats.files += 1;
            if stat.nlink > 1 && !self.seen.insert((stat.dev, stat.ino)) {
                return;
            }
            self.stats.bytes = self.stats.bytes.saturating_add(stat.disk_bytes);
        }
    }

    fn finish(self) -> (u64, TreeStats, i64) {
        (self.acc.finish(), self.stats, self.written)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Sample {
    pub measured: MeasuredCache,
    /// 从 `/` 逐段无跟随打开缓存根目录得到的真实目录链身份（含工作目录及其全部父目录）。
    dir_ids: Option<Vec<FileIdentity>>,
    wt_guard: Option<WorktreeGuard>,
    tree: Option<u64>,
}

fn candidate_scope_valid(c: &CacheCandidate, repo: &Repo) -> bool {
    match &c.scope {
        CacheScope::Worktree(wt) => c
            .path
            .strip_prefix(wt)
            .is_ok_and(|rel| !rel.as_os_str().is_empty()),
        CacheScope::Center { owner, owner_dir } => {
            owner != crate::NAME
                && c.path
                    .strip_prefix(&repo.data_dir)
                    .is_ok_and(|rel| !rel.as_os_str().is_empty())
                && c.path.strip_prefix(owner_dir).is_ok()
                && owner_dir.strip_prefix(&repo.data_dir).is_ok()
        }
    }
}

impl Sample {
    pub fn take(candidate: CacheCandidate, repo: &Repo) -> Option<Self> {
        if platform::supports_pinned_dir_ops()
            && !candidate.is_symlink
            && candidate_scope_valid(&candidate, repo)
        {
            match DirFd::open_absolute(&candidate.path) {
                Ok((root_fd, dir_ids)) => {
                    let wt_guard = candidate
                        .scope
                        .worktree()
                        .and_then(|wt| WorktreeGuard::capture(wt, &repo.common_dir));
                    let mut tm = TreeMeasure::new();
                    if VerifiedTree::capture_observed(&root_fd, |rel, st, link| {
                        tm.observe(rel, st, link);
                    })
                    .is_some()
                    {
                        let (tree, stats, written) = tm.finish();
                        let dir_ids = DirFd::open_absolute(&candidate.path)
                            .ok()
                            .map(|(_, ids)| ids)
                            .filter(|ids| *ids == dir_ids);
                        return Some(Self {
                            measured: MeasuredCache {
                                candidate,
                                bytes: stats.bytes,
                                files: stats.files,
                                written,
                                has_mount: false,
                            },
                            dir_ids,
                            wt_guard,
                            tree: Some(tree),
                        });
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => return None,
                Err(_) => {}
            }
        }

        let measured = measure::measure_cache(candidate)?;
        Some(Self {
            measured,
            dir_ids: None,
            wt_guard: None,
            tree: None,
        })
    }

    pub fn dir_ids(&self) -> Option<&[FileIdentity]> {
        self.dir_ids.as_deref()
    }

    pub fn has_valid_tag(&self, dir_fd: &DirFd) -> bool {
        self.measured.candidate.why != CacheWhy::Tag || has_cachedir_tag_in_dir(dir_fd)
    }

    pub fn worktree_guard_ok(&self, repo: &Repo) -> bool {
        match &self.measured.candidate.scope {
            CacheScope::Worktree(_) => self
                .wt_guard
                .as_ref()
                .is_some_and(WorktreeGuard::matches_now),
            CacheScope::Center { .. } => {
                candidate_scope_valid(&self.measured.candidate, repo)
                    && DirFd::open_absolute(&repo.common_dir).is_ok()
            }
        }
    }

    pub fn same_root(&self, repo: &Repo) -> bool {
        let Some(expected) = &self.dir_ids else {
            return false;
        };
        let Ok((root_fd, current)) = DirFd::open_absolute(&self.measured.candidate.path) else {
            return false;
        };
        current == *expected && self.worktree_guard_ok(repo) && self.has_valid_tag(&root_fd)
    }

    /// 在单趟 `DirFd` 遍历中核对移入 `staging/`（或跨文件系统原地）缓存树与扫描快照完全一致，
    /// 并用 `c.scope.cwd_scope_dir()` 与实际路径核查当前无进程占用，返回 `VerifiedTree`。
    pub fn verify_and_capture_tree(
        &self,
        parent_fd: &DirFd,
        name: &OsStr,
        abs_path: &Path,
        cfg: &Config,
    ) -> Option<VerifiedTree> {
        let c = &self.measured.candidate;
        if self.tree.is_none() || self.measured.has_mount {
            return None;
        }
        let root_fd = parent_fd.open_dir(name).ok()?;
        if !self.has_valid_tag(&root_fd) {
            return None;
        }
        if platform::supports_process_table() {
            let table = platform::list_processes()?;
            let ignored = inuse::ancestor_pids(&table, std::process::id());
            let now_secs = now();
            let scope_dir = c.scope.cwd_scope_dir();
            if inuse::check_dir_processes(
                abs_path,
                scope_dir,
                &table,
                &ignored,
                Some(cfg.idle),
                now_secs,
            )
            .is_some()
            {
                return None;
            }
            if abs_path != c.path
                && (inuse::check_dir_processes(
                    abs_path,
                    abs_path,
                    &table,
                    &ignored,
                    Some(cfg.idle),
                    now_secs,
                )
                .is_some()
                    || inuse::check_dir_processes(
                        &c.path,
                        scope_dir,
                        &table,
                        &ignored,
                        Some(cfg.idle),
                        now_secs,
                    )
                    .is_some())
            {
                return None;
            }
        }

        let mut tm = TreeMeasure::new();
        let verified = VerifiedTree::capture_observed(&root_fd, |rel, st, link| {
            tm.observe(rel, st, link);
        })?;
        let (tree, stats, written) = tm.finish();
        if Some(tree) != self.tree
            || stats.bytes != self.measured.bytes
            || stats.files != self.measured.files
            || written != self.measured.written
        {
            return None;
        }
        Some(verified)
    }
}

/// 一个工作目录可能有多块缓存。只对需要复核的目录重问一次 git。
#[derive(Default)]
pub(super) struct Review {
    config: Option<git::ConfigWatch<Config>>,
}

impl Review {
    pub fn check_config(&mut self, repo: &Repo, cfg: &Config) -> Result<()> {
        let watch = self
            .config
            .get_or_insert_with(|| git::ConfigWatch::new(&repo.common_dir));
        let current_cfg = watch
            .get_or_load(|| Config::load(repo))
            .map_err(|_| changed::<()>(&repo.common_dir).unwrap_err())?;
        if current_cfg != cfg {
            return changed(&repo.common_dir);
        }
        Ok(())
    }

    pub fn verify(&mut self, repo: &Repo, cfg: &Config, sample: &Sample) -> Result<()> {
        let c = &sample.measured.candidate;
        if c.is_symlink {
            return Ok(()); // 永不删除，也不贡献字节数。
        }
        if !sample.same_root(repo) || sample.tree.is_none() {
            return changed(&c.path);
        }
        self.check_config(repo, cfg)?;
        let worktrees = repo
            .worktrees()
            .map_err(|_| changed::<()>(&c.path).unwrap_err())?;
        let roots: Vec<_> = worktrees
            .iter()
            .map(|wt| fsutil::normalize_path(&wt.path))
            .collect();
        let scan = if let Some(path) = c.scope.worktree() {
            let Some(wt) = worktrees.iter().find(|wt| wt.path == path && !wt.locked) else {
                return changed(path);
            };
            let dirs =
                git::discover_dirs(path, false).map_err(|_| changed::<()>(path).unwrap_err())?;
            if dirs.common_dir != repo.common_dir
                || dirs.worktree.as_deref() != Some(path)
                || (!wt.is_main
                    && !crate::prune_guard::verify_exact_worktree_in_repo(
                        &repo.common_dir,
                        path,
                        &dirs.git_dir,
                    ))
            {
                return changed(path);
            }
            match find::scan_worktree(wt, cfg).map_err(|_| changed::<()>(&c.path).unwrap_err())? {
                Some(scan) => Some(scan),
                None => return changed(&c.path),
            }
        } else {
            None
        };
        if c.scope.worktree().is_some()
            && !scan.as_ref().is_some_and(|scan| {
                scan.caches
                    .iter()
                    .any(|item| item.path == c.path && item.why == c.why && !item.is_symlink)
            })
        {
            return changed(&c.path);
        }
        if c.has_worktree != find::cache_contains_worktree(&c.path, &roots)
            || Sample::take(c.clone(), repo).as_ref() != Some(sample)
        {
            return changed(&c.path);
        }
        Ok(())
    }
}

pub(super) fn changed<T>(path: &Path) -> Result<T> {
    err(
        "changed",
        format!("{} 在扫描后有变化或无法核实，请重新清理", path.display()),
    )
}
