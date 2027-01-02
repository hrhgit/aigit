//! 锁外量缓存并在持锁删除前复核目录链身份、工作目录身份、配置与树指纹。

use crate::config::Config;
use crate::fileclass::PrivateFiles;
use crate::find::{self, CacheCandidate, CacheScope};
use crate::measure::{self, MeasuredCache};
use crate::project::Scan;
use crate::prune_guard::strip_trailing_sep;
use crate::{Repo, Result, err};
use aigit_plugin_kit::platform::{self, FileIdentity, FileStamp};
use aigit_plugin_kit::{fsutil, git};
use std::fs::{self, Metadata};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
struct ComponentStamp {
    is_symlink: bool,
    dev_ino: Option<(u64, u64)>,
    win_id: Option<FileIdentity>,
}

impl ComponentStamp {
    fn from_meta(path: &Path, meta: &Metadata) -> Self {
        let is_symlink = meta.file_type().is_symlink();
        let dev_ino = platform::file_disk_info(meta)
            .hardlink
            .map(|(dev, ino, _)| (dev, ino));
        let win_id = if dev_ino.is_none() && !is_symlink {
            platform::file_identity(path)
        } else {
            None
        };
        Self {
            is_symlink,
            dev_ino,
            win_id,
        }
    }
}

/// 逐段采集 `path` 的目录链身份：从 `real_from`（工作目录或中心数据目录）向下必须全为真实目录，
/// 上层祖先允许既有系统软链接（如 macOS `/var`），但任何替换或改挂软链接都会改变链戳。
fn capture_path_chain(path: &Path, real_from: &Path) -> Option<Vec<ComponentStamp>> {
    let clean_path = strip_trailing_sep(path);
    let clean_from = strip_trailing_sep(real_from);
    if !clean_path.starts_with(&clean_from) {
        return None;
    }
    let mut cur = PathBuf::new();
    let mut chain = Vec::new();
    for comp in clean_path.components() {
        cur.push(comp.as_os_str());
        if matches!(comp, Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cur).ok()?;
        let is_symlink = meta.file_type().is_symlink();
        if cur.starts_with(&clean_from) {
            if is_symlink || !meta.file_type().is_dir() {
                return None;
            }
        } else if !is_symlink && !meta.file_type().is_dir() {
            return None;
        }
        chain.push(ComponentStamp::from_meta(&cur, &meta));
    }
    (!chain.is_empty()).then_some(chain)
}

#[derive(Clone, PartialEq, Eq)]
struct GitFileGuard {
    wt_path: PathBuf,
    dot_git_stamp: FileStamp,
    admin_path: PathBuf,
    admin_id: FileIdentity,
    gitdir_stamp: Option<FileStamp>,
    check_unlocked: bool,
}

#[derive(Clone, PartialEq, Eq)]
enum WorktreeGuard {
    MainDir { dot_git: PathBuf, id: FileIdentity },
    GitFile(Box<GitFileGuard>),
}

impl WorktreeGuard {
    fn capture(wt_path: &Path, common_dir: &Path) -> Option<Self> {
        if !fs::symlink_metadata(wt_path).is_ok_and(|m| m.file_type().is_dir()) {
            return None;
        }
        let dot_git = wt_path.join(".git");
        let st = fs::symlink_metadata(&dot_git).ok()?;
        if st.file_type().is_dir() {
            let id = platform::file_identity(&dot_git)?;
            let common_id = platform::file_identity(common_dir)?;
            return (id == common_id).then_some(Self::MainDir { dot_git, id });
        }
        if !st.file_type().is_file() {
            return None;
        }
        let dot_git_stamp = platform::file_stamp(&dot_git)?;
        let dirs = git::discover_dirs(wt_path, false).ok()?;
        if dirs.common_dir != common_dir || dirs.worktree.as_deref() != Some(wt_path) {
            return None;
        }
        if !fs::symlink_metadata(&dirs.git_dir).is_ok_and(|m| m.file_type().is_dir()) {
            return None;
        }
        let admin_id = platform::file_identity(&dirs.git_dir)?;
        let is_linked = dirs.git_dir != dirs.common_dir;
        let gitdir_stamp = if is_linked {
            if !crate::prune_guard::verify_exact_worktree_in_repo(
                common_dir,
                wt_path,
                &dirs.git_dir,
            ) {
                return None;
            }
            Some(platform::file_stamp(&dirs.git_dir.join("gitdir"))?)
        } else {
            None
        };
        Some(Self::GitFile(Box::new(GitFileGuard {
            wt_path: wt_path.to_path_buf(),
            dot_git_stamp,
            admin_path: dirs.git_dir,
            admin_id,
            gitdir_stamp,
            check_unlocked: is_linked,
        })))
    }

    fn locked(&self) -> bool {
        matches!(self, Self::GitFile(g) if g.check_unlocked
            && !fs::symlink_metadata(g.admin_path.join("locked"))
                .is_err_and(|e| e.kind() == ErrorKind::NotFound))
    }

    fn matches_now(&self) -> bool {
        match self {
            Self::MainDir { dot_git, id } => {
                fs::symlink_metadata(dot_git).is_ok_and(|m| m.file_type().is_dir())
                    && platform::file_identity(dot_git) == Some(*id)
            }
            Self::GitFile(g) => {
                let dot_git = g.wt_path.join(".git");
                fs::symlink_metadata(&g.wt_path).is_ok_and(|m| m.file_type().is_dir())
                    && fs::symlink_metadata(&dot_git).is_ok_and(|m| m.file_type().is_file())
                    && platform::file_stamp(&dot_git) == Some(g.dot_git_stamp)
                    && fs::symlink_metadata(&g.admin_path).is_ok_and(|m| m.file_type().is_dir())
                    && platform::file_identity(&g.admin_path) == Some(g.admin_id)
                    && g.gitdir_stamp.is_none_or(|gs| {
                        platform::file_stamp(&g.admin_path.join("gitdir")) == Some(gs)
                    })
                    && (!g.check_unlocked
                        || fs::symlink_metadata(g.admin_path.join("locked"))
                            .is_err_and(|e| e.kind() == ErrorKind::NotFound))
            }
        }
    }
}

fn observe_tree_entry(
    hasher: &mut DefaultHasher,
    rel: &Path,
    meta: &platform::DiskMetadata,
    read_link: impl FnOnce() -> Option<PathBuf>,
) {
    use platform::EntryType;
    rel.hash(hasher);
    let kind = match meta.kind {
        EntryType::Symlink => 1,
        EntryType::Dir => 2,
        EntryType::File => 3,
        EntryType::Other => 4,
    };
    hasher.write_u8(kind);
    if meta.kind == EntryType::Symlink {
        read_link().hash(hasher);
    }
    hasher.write_u64(meta.len);
    hasher.write_u128(meta.modified.as_nanos());
    if let Some((dev, ino, _)) = meta.disk.hardlink {
        hasher.write_u64(dev);
        hasher.write_u64(ino);
    }
}

fn candidate_scope_root<'a>(c: &'a CacheCandidate, repo: &'a Repo) -> Option<&'a Path> {
    match &c.scope {
        CacheScope::Build { .. } => c
            .path
            .starts_with(crate::build::root(&repo.common_dir))
            .then_some(repo.common_dir.as_path()),
        CacheScope::Worktree(wt) => c
            .path
            .strip_prefix(wt)
            .is_ok_and(|rel| !rel.as_os_str().is_empty())
            .then_some(wt.as_path()),
        CacheScope::Center { owner, owner_dir } => (owner != crate::NAME
            && c.path
                .strip_prefix(&repo.data_dir)
                .is_ok_and(|rel| !rel.as_os_str().is_empty())
            && c.path.strip_prefix(owner_dir).is_ok()
            && owner_dir.strip_prefix(&repo.data_dir).is_ok())
        .then_some(repo.data_dir.as_path()),
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Sample {
    pub measured: MeasuredCache,
    dir_chain: Option<Vec<ComponentStamp>>,
    wt_guard: Option<WorktreeGuard>,
    tree: Option<u64>,
}

impl Sample {
    /// 预演只报告测量结果，无需采集删除前用来比对的身份和树指纹。
    pub fn preview(
        candidate: CacheCandidate,
        scan: Option<&mut Scan>,
        private: Option<&mut PrivateFiles<'_>>,
    ) -> Option<Self> {
        let measured = match private {
            Some(files) => measure::measure_accounted(candidate, scan, |path, meta| {
                files.observe(path, meta);
            }),
            None => measure::measure_totals(candidate, scan),
        }?;
        Some(Self {
            measured,
            dir_chain: None,
            wt_guard: None,
            tree: None,
        })
    }

    pub fn take(
        candidate: CacheCandidate,
        repo: &Repo,
        scan: Option<&mut Scan>,
        mut private: Option<&mut PrivateFiles<'_>>,
    ) -> Option<Self> {
        let scope_root = candidate_scope_root(&candidate, repo).map(Path::to_path_buf);
        let chain_before = if !candidate.is_symlink {
            scope_root
                .as_deref()
                .and_then(|root| capture_path_chain(&candidate.path, root))
        } else {
            None
        };
        let wt_guard = if chain_before.is_some() {
            candidate
                .scope
                .worktree()
                .and_then(|wt| WorktreeGuard::capture(wt, &repo.common_dir))
        } else {
            None
        };

        let cache_root = candidate.path.clone();
        let mut hasher = DefaultHasher::new();
        let mut complete = true;
        let measured = measure::measure_accounted(candidate, scan, |rel, meta| {
            if let Some(files) = &mut private {
                files.observe(rel, meta);
            }
            match meta {
                Some(m) => observe_tree_entry(&mut hasher, rel, m, || {
                    if rel.as_os_str().is_empty() {
                        fs::read_link(&cache_root).ok()
                    } else {
                        fs::read_link(cache_root.join(rel)).ok()
                    }
                }),
                None => complete = false,
            }
        })?;

        let dir_chain = chain_before.filter(|before| {
            !measured.candidate.is_symlink
                && !measured.has_mount
                && scope_root
                    .as_deref()
                    .and_then(|root| capture_path_chain(&measured.candidate.path, root))
                    .is_some_and(|after| after == *before)
        });
        let tree = (complete && dir_chain.is_some()).then(|| hasher.finish());

        Some(Self {
            measured,
            dir_chain,
            wt_guard,
            tree,
        })
    }

    pub fn scope_root<'a>(&'a self, repo: &'a Repo) -> Option<&'a Path> {
        candidate_scope_root(&self.measured.candidate, repo)
    }

    pub fn remeasure_bytes(&self, repo: &Repo, scan: Option<&mut Scan>) -> u64 {
        let c = &self.measured.candidate;
        if !self
            .scope_root(repo)
            .is_some_and(|root| capture_path_chain(&c.path, root).is_some())
        {
            return 0;
        }
        measure::complete_bytes(c.clone(), scan)
    }

    pub fn worktree_guard_ok(&self, repo: &Repo) -> bool {
        match &self.measured.candidate.scope {
            CacheScope::Worktree(_) => self
                .wt_guard
                .as_ref()
                .is_some_and(WorktreeGuard::matches_now),
            CacheScope::Center { .. } | CacheScope::Build { .. } => {
                self.scope_root(repo).is_some()
                    && fs::symlink_metadata(&repo.common_dir).is_ok_and(|m| m.file_type().is_dir())
            }
        }
    }

    pub fn worktree_git_dir(&self) -> Option<&Path> {
        match self.wt_guard.as_ref()? {
            WorktreeGuard::MainDir { dot_git, .. } => Some(dot_git),
            WorktreeGuard::GitFile(g) => Some(&g.admin_path),
        }
    }

    pub fn locked_now(&self) -> bool {
        self.wt_guard.as_ref().is_some_and(WorktreeGuard::locked)
    }

    pub fn same_root(&self, repo: &Repo) -> bool {
        let Some(expected) = &self.dir_chain else {
            return false;
        };
        let Some(root) = self.scope_root(repo) else {
            return false;
        };
        let c = &self.measured.candidate;
        let tag_ok = !c.why.requires_tag() || find::has_cachedir_tag(&c.path);
        capture_path_chain(&c.path, root).as_ref() == Some(expected)
            && self.worktree_guard_ok(repo)
            && tag_ok
    }
}

/// 一个工作目录可能有多块缓存。只对需要复核的目录重问一次 git。
#[derive(Default)]
pub(super) struct Review {
    config: Option<git::ConfigWatch<Config>>,
    pub common_id: Option<FileIdentity>,
}

impl Review {
    pub fn check_config(&mut self, repo: &Repo, cfg: &Config) -> Result<()> {
        if self.common_id.is_none() || platform::file_identity(&repo.common_dir) != self.common_id {
            return round_changed(&repo.common_dir);
        }
        let watch = self
            .config
            .get_or_insert_with(|| git::ConfigWatch::new(&repo.common_dir));
        let current_cfg = watch
            .get_or_load(|| Config::load(repo))
            .map_err(|_| round_changed::<()>(&repo.common_dir).unwrap_err())?;
        if current_cfg != cfg {
            return round_changed(&repo.common_dir);
        }
        Ok(())
    }

    pub fn verify(&mut self, repo: &Repo, cfg: &Config, sample: &mut Sample) -> Result<()> {
        self.check_config(repo, cfg)?;
        if sample.locked_now() {
            return err(crate::inuse::REASON_LOCKED, "工作目录被 Git 锁定");
        }
        let c = &sample.measured.candidate;
        if c.is_symlink {
            return Ok(()); // 永不删除，也不贡献字节数。
        }
        if !sample.same_root(repo) || sample.tree.is_none() {
            return changed(&c.path);
        }
        if matches!(c.scope, CacheScope::Build { .. }) {
            // This locked generation has just been checked against its complete
            // flat manifest. A nested worktree would add a .git file or directory.
            if Sample::take(c.clone(), repo, None, None).as_ref() != Some(sample) {
                return changed(&c.path);
            }
            return Ok(());
        }
        let worktrees = repo
            .worktrees()
            .map_err(|_| round_changed::<()>(&repo.common_dir).unwrap_err())?;
        let roots: Vec<_> = worktrees
            .iter()
            .map(|wt| fsutil::normalize_path(&wt.path))
            .collect();
        if let Some(path) = c.scope.worktree() {
            let Some(wt) = worktrees.iter().find(|wt| wt.path == path) else {
                return changed(path);
            };
            if wt.locked {
                return err(crate::inuse::REASON_LOCKED, "工作目录被 Git 锁定");
            }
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
            let Some(scan) = find::scan_worktree_for(wt, cfg, Some(&c.path))
                .map_err(|_| changed::<()>(&c.path).unwrap_err())?
            else {
                return changed(&c.path);
            };
            if let Some(error) = scan.declaration_error {
                return err(crate::inuse::REASON_DECLARATION, error);
            }
            let Some(current) = scan
                .caches
                .into_iter()
                .find(|item| item.path == c.path && !item.is_symlink)
            else {
                return changed(&c.path);
            };
            if let Some(reason) = crate::inuse::protection_reason(&current) {
                sample.measured.candidate.protection = current.protection;
                return err(reason, crate::inuse::describe_reason(Some(reason)));
            }
            if current.why != c.why {
                return changed(&c.path);
            }
        }
        if c.has_worktree != find::cache_contains_worktree(&c.path, &roots)
            || Sample::take(c.clone(), repo, None, None).as_ref() != Some(sample)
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

fn round_changed<T>(path: &Path) -> Result<T> {
    err(
        "round_changed",
        format!("仓库配置或身份已变化：{}", path.display()),
    )
}

#[test]
fn fingerprint_uses_full_paths_only_for_links_and_matches_original_order() {
    use crate::find::CacheWhy;
    use aigit_test_kit::TestRepo;

    let lab = TestRepo::scratch("aigit-disk", "fingerprint");
    let root = lab.repo.join("some/deep/cache");
    fs::create_dir_all(root.join("inner/empty")).unwrap();
    lab.git(&lab.repo, &["init", "-q"]);
    let repo = Repo::discover(&lab.repo).unwrap();
    fs::write(root.join("inner/file"), [7; 123]).unwrap();
    fs::hard_link(root.join("inner/file"), root.join("hard")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink("inner", root.join("link")).unwrap();
        symlink("missing", root.join("inner/broken")).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join("pipe"))
                .status()
                .unwrap()
                .success()
        );
    }
    let candidate = CacheCandidate {
        path: root.clone(),
        scope: CacheScope::Worktree(lab.repo.clone()),
        why: CacheWhy::Tag,
        is_symlink: false,
        has_worktree: false,
        locked: false,
        protection: None,
    };

    // 独立按旧顺序读完整路径，再去掉缓存根。先看完一层，再进入子目录。
    let paths = [
        "",
        "hard",
        "inner",
        #[cfg(unix)]
        "link",
        #[cfg(unix)]
        "pipe",
        #[cfg(unix)]
        "inner/broken",
        "inner/empty",
        "inner/file",
    ];
    let mut expected = DefaultHasher::new();
    for name in paths {
        let path = root.join(name);
        let rel = path.strip_prefix(&root).unwrap();
        let meta = platform::DiskMetadata::from(&fs::symlink_metadata(&path).unwrap());
        observe_tree_entry(&mut expected, rel, &meta, || fs::read_link(&path).ok());
    }
    let mut actual = DefaultHasher::new();
    let mut visits = 0;
    let mut lookups = 0;
    measure::measure_accounted(candidate.clone(), None, |rel, meta| {
        assert_eq!(rel, Path::new(paths[visits]));
        visits += 1;
        observe_tree_entry(&mut actual, rel, meta.unwrap(), || {
            lookups += 1;
            fs::read_link(root.join(rel)).ok()
        });
    })
    .unwrap();
    assert_eq!(visits, paths.len());
    assert_eq!(lookups, if cfg!(unix) { 2 } else { 0 });
    assert_eq!(actual.finish(), expected.finish());
    let sample = Sample::take(candidate, &repo, None, None).unwrap();
    assert_eq!(sample.tree, Some(expected.finish()));
}
