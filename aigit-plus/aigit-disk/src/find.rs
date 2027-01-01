//! 找缓存：从 `git worktree list` 的每个工作目录和中心数据目录里找出全部缓存块。

mod center;

use crate::config::Config;
use crate::fileclass::DirectoryMatcher;
use crate::generated::{self, GeneratedEntry};
use crate::{Repo, Result};
use aigit_plugin_kit::fileclass::{CACHE, Declarations, Matcher, Rules};
use aigit_plugin_kit::fsutil::normalize_path;
use aigit_plugin_kit::git::{self, WorktreeInfo};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Cache Directory Tagging Specification (<https://bford.info/cachedir/>) 规定的固定开头。
pub const CACHEDIR_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// 凭什么把一块目录认成缓存。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheWhy {
    Tag,
    Declared,
    Config(String),
}

impl CacheWhy {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Tag => "tag",
            Self::Declared => "declared",
            Self::Config(_) => "config",
        }
    }

    pub fn pattern(&self) -> Option<&str> {
        match self {
            Self::Tag | Self::Declared => None,
            Self::Config(p) => Some(p.as_str()),
        }
    }

    pub fn requires_tag(&self) -> bool {
        matches!(self, Self::Tag)
    }
}

/// 一块缓存属于哪个作用域。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheScope {
    Worktree(PathBuf),
    Center {
        owner: String,
        owner_dir: PathBuf,
    },
    Build {
        lock: PathBuf,
        evidence: crate::build::Evidence,
        repeated: bool,
    },
}

impl CacheScope {
    pub fn worktree(&self) -> Option<&Path> {
        match self {
            Self::Worktree(p) => Some(p.as_path()),
            Self::Center { .. } | Self::Build { .. } => None,
        }
    }

    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Worktree(_) => None,
            Self::Center { owner, .. } => Some(owner.as_str()),
            Self::Build { .. } => Some("aigit-build-cache"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheProtection {
    Keep,
    Private(String),
    DeclarationError,
    Changed,
}

/// 发现的一块缓存（尚未测量大小与写入时间）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheCandidate {
    pub path: PathBuf,
    pub why: CacheWhy,
    pub scope: CacheScope,
    pub is_symlink: bool,
    /// 缓存根目录等于或包含本仓库的某个工作目录（结构不可清）。
    pub has_worktree: bool,
    pub locked: bool,
    pub protection: Option<CacheProtection>,
}

/// 工作目录里一条被 git 忽略的叶项（供 `du` 和 `prune` 分类统计）。
#[derive(Debug, Clone)]
pub struct IgnoredEntry {
    pub rel: String,
    pub abs: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
}

/// 单个工作目录的扫描结果。
#[derive(Debug, Clone)]
pub struct WorktreeScan {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub is_main: bool,
    pub locked: bool,
    pub lock_reason: Option<String>,
    pub caches: Vec<CacheCandidate>,
    pub generated: Vec<GeneratedEntry>,
    pub ignored_entries: Vec<IgnoredEntry>,
    pub declaration_error: Option<String>,
    pub has_keep: bool,
}

/// 全仓库发现的全部工作目录与缓存。
#[derive(Debug, Clone)]
pub struct DiscoverResult {
    pub worktrees: Vec<WorktreeScan>,
    pub center_caches: Vec<CacheCandidate>,
}

/// 目录顶上是否有合法的 `CACHEDIR.TAG`（开头精确匹配规范签名）。
pub fn has_cachedir_tag(dir: &Path) -> bool {
    let tag = dir.join("CACHEDIR.TAG");
    if !fs::symlink_metadata(&tag).is_ok_and(|m| m.file_type().is_file()) {
        return false;
    }
    let Ok(mut f) = File::open(&tag) else {
        return false;
    };
    let mut buf = [0u8; CACHEDIR_TAG_SIGNATURE.len()];
    f.read_exact(&mut buf).is_ok() && buf == CACHEDIR_TAG_SIGNATURE
}

pub fn filter_leaf_entries(records: Vec<String>) -> Vec<String> {
    git::filter_leaf_entries(records)
}

/// 判断缓存目录 `cache_path` 是否包含任一工作目录（等于缓存根或在其下方）。
pub fn cache_contains_worktree(cache_path: &Path, normalized_worktrees: &[PathBuf]) -> bool {
    let cache_norm = normalize_path(cache_path);
    normalized_worktrees
        .iter()
        .any(|wt| wt.starts_with(&cache_norm))
}

/// 统计占用时还要区分生成物和其它忽略项。
pub fn discover_all(repo: &Repo, cfg: &Config) -> Result<DiscoverResult> {
    discover(
        repo,
        &repo.worktrees()?,
        cfg,
        true,
        None,
        |wt, rules, matcher, _| {
            check_private(wt, rules, matcher, None);
        },
    )
}

/// 清理只查缓存，du 还需要生成物。整仓计量和发现同在一轮时共用中心样本。
pub(crate) fn discover(
    repo: &Repo,
    wts: &[WorktreeInfo],
    cfg: &Config,
    include_generated: bool,
    mut accounting: Option<&mut crate::project::Scan>,
    mut inspect: impl FnMut(&mut WorktreeScan, &Rules, &mut Matcher, Option<&mut crate::project::Scan>),
) -> Result<DiscoverResult> {
    let wt_norms: Vec<PathBuf> = wts.iter().map(|wt| normalize_path(&wt.path)).collect();
    let mut worktrees = Vec::with_capacity(wts.len());
    let mut matcher = DirectoryMatcher::for_worktrees(wts.len());
    for wt in wts {
        if let Some((mut scan, rules)) = scan(wt, cfg, include_generated, None, &mut matcher)? {
            for c in &mut scan.caches {
                c.has_worktree = cache_contains_worktree(&c.path, &wt_norms);
            }
            inspect(
                &mut scan,
                &rules,
                &mut matcher.git,
                accounting.as_deref_mut(),
            );
            worktrees.push(scan);
        }
    }
    let mut center_caches = center::scan(&repo.data_dir, accounting);
    crate::build::discover(repo, &mut center_caches);
    for c in &mut center_caches {
        c.has_worktree = cache_contains_worktree(&c.path, &wt_norms);
    }
    Ok(DiscoverResult {
        worktrees,
        center_caches,
    })
}

/// 回收工作目录前，单独检查其中的忽略项、缓存和生成物。
pub fn scan_worktree(wt: &WorktreeInfo, cfg: &Config) -> Result<Option<WorktreeScan>> {
    scan_worktree_for(wt, cfg, None)
}

/// 删除前只检查目标块内的私密文件。
pub(crate) fn scan_worktree_for(
    wt: &WorktreeInfo,
    cfg: &Config,
    only_cache_at: Option<&Path>,
) -> Result<Option<WorktreeScan>> {
    let mut matcher = DirectoryMatcher::default();
    let Some((mut worktree, rules)) = scan(
        wt,
        cfg,
        only_cache_at.is_none(),
        only_cache_at,
        &mut matcher,
    )?
    else {
        return Ok(None);
    };
    check_private(&mut worktree, &rules, &mut matcher.git, only_cache_at);
    Ok(Some(worktree))
}

/// 回收目录或删除前复核时只查声明，不能用上次计量的结果。
fn check_private(
    wt: &mut WorktreeScan,
    rules: &Rules,
    matcher: &mut Matcher,
    only_cache_at: Option<&Path>,
) {
    crate::fileclass::inspect(wt, rules, matcher, only_cache_at, |cache, files| {
        let files = files?;
        crate::measure::measure_accounted(cache.clone(), None, |path, meta| {
            files.observe(path, meta);
        })
        .map(|_| ())
    });
}

fn scan(
    wt: &WorktreeInfo,
    cfg: &Config,
    include_generated: bool,
    only_cache_at: Option<&Path>,
    matcher: &mut DirectoryMatcher,
) -> Result<Option<(WorktreeScan, Rules)>> {
    if !wt.path.is_dir() {
        return Ok(None);
    }
    let branch = wt
        .branch
        .as_deref()
        .map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_string());

    let mut std_cmd = git::command(&wt.path);
    std_cmd.args([
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ]);
    let std_out = git::output(&mut std_cmd, None)?.checked(|| {
        format!(
            "git -C {} ls-files --others --ignored --exclude-standard --directory",
            wt.path.display()
        )
    })?;
    let std_leaves = filter_leaf_entries(std_out.records());

    let mut ignored_entries = Vec::with_capacity(if include_generated {
        std_leaves.len()
    } else {
        0
    });
    let mut candidate_dirs: Vec<String> = Vec::new();
    let mut found: Vec<(String, CacheCandidate)> = Vec::new();
    let mut found_rels: HashSet<String> = HashSet::new();

    for raw in std_leaves {
        let is_slash = raw.ends_with('/');
        let rel = raw.trim_end_matches('/').to_string();
        if rel.is_empty() {
            continue;
        }
        let abs = wt.path.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        let is_dir_entry = is_slash || (is_symlink && abs.is_dir());

        if include_generated {
            ignored_entries.push(IgnoredEntry {
                rel: rel.clone(),
                abs: abs.clone(),
                is_dir: is_dir_entry,
                is_symlink,
            });
        }

        if is_dir_entry {
            candidate_dirs.push(rel.clone());
            if has_cachedir_tag(&abs) {
                found_rels.insert(rel.clone());
                found.push((
                    rel,
                    CacheCandidate {
                        path: abs,
                        why: CacheWhy::Tag,
                        scope: CacheScope::Worktree(wt.path.clone()),
                        is_symlink,
                        has_worktree: false,
                        locked: false,
                        protection: None,
                    },
                ));
            }
        }
    }

    if !cfg.cache.is_empty() && !candidate_dirs.is_empty() {
        find_config_caches(&wt.path, cfg, &candidate_dirs, &mut found, &mut found_rels)?;
    }

    let (declarations, mut declaration_error) = match Declarations::read(&wt.path) {
        Ok(declarations) => (declarations, None),
        Err(e) => (
            Declarations {
                private: Rules::default(),
                cache: Rules::read(&wt.path.join(CACHE)).unwrap_or_default(),
            },
            Some(e.message),
        ),
    };
    match crate::fileclass::declared_caches(
        &wt.path,
        &candidate_dirs,
        &declarations.cache,
        matcher,
        only_cache_at,
    ) {
        Ok(mut declared) => {
            // 声明优先于同一路径上的其它依据，外层仍覆盖内层。
            declared.append(&mut found);
            found = declared;
        }
        Err(e) => {
            declaration_error.get_or_insert(e.message);
        }
    }
    let keep = git::Git::discover(&wt.path, false)
        .and_then(|git| aigit_plugin_kit::fileclass::keep_dirs(&git))
        .unwrap_or_else(|e| {
            declaration_error.get_or_insert(e.message);
            Vec::new()
        });
    let mut caches = dedup_nested(found);
    for cache in &mut caches {
        cache.locked = wt.locked;
        if keep.iter().any(|dir| {
            let path = wt.path.join(dir);
            path.starts_with(&cache.path) || cache.path.starts_with(&path)
        }) {
            cache.protection = Some(CacheProtection::Keep);
        }
    }
    let generated = if include_generated {
        generated::find_generated(&wt.path, &cfg.generated, &ignored_entries, &caches)?
    } else {
        Vec::new()
    };
    Ok(Some((
        WorktreeScan {
            path: wt.path.clone(),
            branch,
            is_main: wt.is_main,
            locked: wt.locked,
            lock_reason: wt.lock_reason.clone(),
            caches,
            generated,
            ignored_entries,
            declaration_error,
            has_keep: !keep.is_empty(),
        },
        declarations.private,
    )))
}

fn find_config_caches(
    wt: &Path,
    cfg: &Config,
    candidate_dirs: &[String],
    found: &mut Vec<(String, CacheCandidate)>,
    found_rels: &mut HashSet<String>,
) -> Result<()> {
    let mut cmd = git::command(wt);
    cmd.args(["ls-files", "--others", "--ignored", "--directory", "-z"]);
    for pat in &cfg.cache {
        cmd.args(["-x", pat]);
    }
    let out = git::output(&mut cmd, None)?
        .checked(|| format!("git -C {} ls-files --others --ignored -x", wt.display()))?;
    let leaves = filter_leaf_entries(out.records());

    for raw in leaves {
        let rel = raw.trim_end_matches('/');
        if rel.is_empty() || found_rels.contains(rel) {
            continue;
        }
        if !is_within_any_candidate(rel, candidate_dirs) {
            continue;
        }
        let abs = wt.join(rel);
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        let is_dir = meta.file_type().is_dir() || (is_symlink && abs.is_dir());
        if !is_dir {
            continue;
        }
        let pattern = resolve_matched_pattern(wt, rel, &cfg.cache);
        found_rels.insert(rel.to_string());
        found.push((
            rel.to_string(),
            CacheCandidate {
                path: abs,
                why: CacheWhy::Config(pattern),
                scope: CacheScope::Worktree(wt.to_path_buf()),
                is_symlink,
                has_worktree: false,
                locked: false,
                protection: None,
            },
        ));
    }
    Ok(())
}

fn is_within_any_candidate(rel: &str, candidates: &[String]) -> bool {
    candidates.iter().any(|c| {
        rel == c
            || (rel.len() > c.len()
                && rel.starts_with(c.as_str())
                && rel.as_bytes()[c.len()] == b'/')
    })
}

fn dedup_nested(mut items: Vec<(String, CacheCandidate)>) -> Vec<CacheCandidate> {
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut kept_rels = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for (rel, cand) in items {
        let nested = kept_rels.contains(&rel)
            || rel
                .match_indices('/')
                .any(|(index, _)| kept_rels.contains(&rel[..index]));
        if !nested {
            kept_rels.insert(rel);
            out.push(cand);
        }
    }
    out
}

pub fn resolve_matched_pattern(wt: &Path, rel: &str, patterns: &[String]) -> String {
    if patterns.len() == 1 {
        return patterns[0].clone();
    }
    let basename = rel.rsplit('/').next().unwrap_or(rel);
    for pat in patterns {
        let trimmed = pat.trim_end_matches('/');
        if trimmed == basename || trimmed.strip_prefix('/') == Some(rel) || trimmed == rel {
            return pat.clone();
        }
    }
    for pat in patterns {
        let mut cmd = git::command(wt);
        cmd.args([
            "ls-files",
            "--others",
            "--ignored",
            "--directory",
            "-z",
            "-x",
            pat,
            "--",
            rel,
        ]);
        if let Ok(out) = git::output(&mut cmd, None)
            && out.code == 0
            && !out.records().is_empty()
        {
            return pat.clone();
        }
    }
    patterns[0].clone()
}

/// 扫描中心数据目录（`<git 公共目录>/aigit`），跳过 `disk/`；找到带标记的目录不再往里走。
pub fn scan_center(data_dir: &Path) -> Vec<CacheCandidate> {
    center::scan(data_dir, None)
}

#[cfg(test)]
#[path = "find_tests.rs"]
mod tests;
