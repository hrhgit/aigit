//! 找缓存：从 `git worktree list` 的每个工作目录和中心数据目录里找出全部缓存块。

use crate::config::Config;
use crate::generated::{self, GeneratedEntry};
use crate::{Repo, Result};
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
    Config(String),
}

impl CacheWhy {
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::Tag => "tag",
            Self::Config(_) => "config",
        }
    }

    pub fn pattern(&self) -> Option<&str> {
        match self {
            Self::Tag => None,
            Self::Config(p) => Some(p.as_str()),
        }
    }
}

/// 一块缓存属于哪个作用域（用于判定第 2 条 `hold` 和第 4 条 `cwd`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheScope {
    Worktree(PathBuf),
    Center { owner: String, owner_dir: PathBuf },
}

impl CacheScope {
    pub fn worktree(&self) -> Option<&Path> {
        match self {
            Self::Worktree(p) => Some(p.as_path()),
            Self::Center { .. } => None,
        }
    }

    pub fn owner(&self) -> Option<&str> {
        match self {
            Self::Worktree(_) => None,
            Self::Center { owner, .. } => Some(owner.as_str()),
        }
    }

    /// 第 4 条检查进程 `cwd` 所用的范围目录。
    pub fn cwd_scope_dir(&self) -> &Path {
        match self {
            Self::Worktree(p) => p.as_path(),
            Self::Center { owner_dir, .. } => owner_dir.as_path(),
        }
    }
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
    let Ok(meta) = fs::symlink_metadata(&tag) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let Ok(mut f) = File::open(&tag) else {
        return false;
    };
    let mut buf = [0u8; CACHEDIR_TAG_SIGNATURE.len()];
    f.read_exact(&mut buf).is_ok() && buf == CACHEDIR_TAG_SIGNATURE
}

/// 过滤 `git ls-files --others --ignored --directory -z` 的输出，去掉仅因“其下全是被忽略内容”
/// 而被 git 顺带列出的父目录折叠项：真正直接匹配规则的目录不会在同一次输出中再出现子项。
pub fn filter_leaf_entries(mut records: Vec<String>) -> Vec<String> {
    records.sort();
    records.dedup();
    let mut out = Vec::with_capacity(records.len());
    for i in 0..records.len() {
        let cur = &records[i];
        if cur.ends_with('/')
            && let Some(next) = records.get(i + 1)
            && next.starts_with(cur.as_str())
        {
            continue;
        }
        out.push(records[i].clone());
    }
    out
}

/// 判断缓存目录 `cache_path` 是否包含任一工作目录（等于缓存根或在其下方）。
pub fn cache_contains_worktree(cache_path: &Path, normalized_worktrees: &[PathBuf]) -> bool {
    let cache_norm = normalize_path(cache_path);
    normalized_worktrees
        .iter()
        .any(|wt| wt.starts_with(&cache_norm))
}

/// 扫描全部非裸、存在的工作目录以及中心数据目录里的缓存。
pub fn discover_all(repo: &Repo, cfg: &Config) -> Result<DiscoverResult> {
    let wts = repo.worktrees()?;
    let wt_norms: Vec<PathBuf> = wts.iter().map(|wt| normalize_path(&wt.path)).collect();
    let mut worktrees = Vec::with_capacity(wts.len());
    for wt in &wts {
        if let Some(scan) = scan_worktree(wt, cfg)? {
            worktrees.push(scan);
        }
    }
    let mut center_caches = scan_center(&repo.data_dir);
    for wt in &mut worktrees {
        for c in &mut wt.caches {
            c.has_worktree = cache_contains_worktree(&c.path, &wt_norms);
        }
    }
    for c in &mut center_caches {
        c.has_worktree = cache_contains_worktree(&c.path, &wt_norms);
    }
    Ok(DiscoverResult {
        worktrees,
        center_caches,
    })
}

/// 扫描单个工作目录里的被忽略项、缓存与生成物（`discover_all` 和 `prune` 共用）。
pub fn scan_worktree(wt: &WorktreeInfo, cfg: &Config) -> Result<Option<WorktreeScan>> {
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

    let mut ignored_entries = Vec::with_capacity(std_leaves.len());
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

        ignored_entries.push(IgnoredEntry {
            rel: rel.clone(),
            abs: abs.clone(),
            is_dir: is_dir_entry,
            is_symlink,
        });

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
                    },
                ));
            }
        }
    }

    if !cfg.cache.is_empty() && !candidate_dirs.is_empty() {
        find_config_caches(&wt.path, cfg, &candidate_dirs, &mut found, &mut found_rels)?;
    }

    let caches = dedup_nested(found);
    let generated = generated::find_generated(&wt.path, &cfg.generated, &ignored_entries, &caches)?;
    Ok(Some(WorktreeScan {
        path: wt.path.clone(),
        branch,
        is_main: wt.is_main,
        locked: wt.locked,
        lock_reason: wt.lock_reason.clone(),
        caches,
        generated,
        ignored_entries,
    }))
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
    let mut kept_rels: Vec<String> = Vec::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for (rel, cand) in items {
        let nested = kept_rels.iter().any(|parent| {
            rel == *parent
                || (rel.len() > parent.len()
                    && rel.starts_with(parent.as_str())
                    && rel.as_bytes()[parent.len()] == b'/')
        });
        if !nested {
            kept_rels.push(rel);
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
    let Ok(top) = fs::read_dir(data_dir) else {
        return Vec::new();
    };
    let mut owners: Vec<(String, PathBuf)> = Vec::new();
    for entry in top.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == crate::NAME {
            continue;
        }
        owners.push((name, entry.path()));
    }
    owners.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::new();
    for (owner, owner_dir) in owners {
        let mut stack = vec![owner_dir.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(meta) = fs::symlink_metadata(&dir) else {
                continue;
            };
            let is_symlink = meta.file_type().is_symlink();
            if is_symlink {
                if dir.is_dir() && has_cachedir_tag(&dir) {
                    out.push(CacheCandidate {
                        path: dir,
                        why: CacheWhy::Tag,
                        scope: CacheScope::Center {
                            owner: owner.clone(),
                            owner_dir: owner_dir.clone(),
                        },
                        is_symlink: true,
                        has_worktree: false,
                    });
                }
                continue;
            }
            if !meta.file_type().is_dir() {
                continue;
            }
            if has_cachedir_tag(&dir) {
                out.push(CacheCandidate {
                    path: dir,
                    why: CacheWhy::Tag,
                    scope: CacheScope::Center {
                        owner: owner.clone(),
                        owner_dir: owner_dir.clone(),
                    },
                    is_symlink: false,
                    has_worktree: false,
                });
                continue;
            }
            let Ok(children) = fs::read_dir(&dir) else {
                continue;
            };
            let mut subdirs: Vec<PathBuf> = children.flatten().map(|e| e.path()).collect();
            subdirs.sort();
            for sub in subdirs.into_iter().rev() {
                stack.push(sub);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_leaf_entries_drops_parent_collapse_dirs() {
        let raw = vec![
            "build/".into(),
            "build/sub/".into(),
            "build/sub/node_modules/".into(),
            "logs/".into(),
            "logs/a.log".into(),
            "target/".into(),
            "target-extra/".into(),
        ];
        assert_eq!(
            filter_leaf_entries(raw),
            vec![
                "build/sub/node_modules/",
                "logs/a.log",
                "target-extra/",
                "target/",
            ]
        );
    }

    #[test]
    fn within_candidate_matches_exact_and_descendant_only() {
        let cands = vec!["build".to_string(), "target".to_string()];
        assert!(is_within_any_candidate("build", &cands));
        assert!(is_within_any_candidate("build/sub/node_modules", &cands));
        assert!(!is_within_any_candidate("build2", &cands));
        assert!(!is_within_any_candidate("other/build", &cands));
    }

    #[test]
    fn dedup_nested_keeps_outer_cache_only() {
        let mk = |rel: &str| {
            (
                rel.to_string(),
                CacheCandidate {
                    path: PathBuf::from(format!("/wt/{rel}")),
                    why: CacheWhy::Tag,
                    scope: CacheScope::Worktree(PathBuf::from("/wt")),
                    is_symlink: false,
                    has_worktree: false,
                },
            )
        };
        let res = dedup_nested(vec![
            mk("build/sub/node_modules"),
            mk("build"),
            mk("build2"),
        ]);
        let paths: Vec<PathBuf> = res.into_iter().map(|c| c.path).collect();
        assert_eq!(
            paths,
            vec![PathBuf::from("/wt/build"), PathBuf::from("/wt/build2")]
        );
    }

    #[test]
    fn cache_contains_worktree_matches_root_descendant_and_missing_paths() {
        let base = std::env::temp_dir().join(format!("aigit-disk-wt-check-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let tmp_cache = base.join("tmp");
        let nested_wt = tmp_cache.join("try");
        let sibling_wt = base.join("tmp2").join("try");
        fs::create_dir_all(&nested_wt).unwrap();
        fs::create_dir_all(&sibling_wt).unwrap();

        let missing_wt = tmp_cache.join("gone-wt");
        let wts = vec![
            normalize_path(&base),
            normalize_path(&nested_wt),
            normalize_path(&sibling_wt),
            normalize_path(&missing_wt),
        ];

        assert!(cache_contains_worktree(&tmp_cache, &wts));
        assert!(cache_contains_worktree(&nested_wt, &wts));
        assert!(cache_contains_worktree(&missing_wt, &wts));
        assert!(!cache_contains_worktree(&base.join("other"), &wts));

        // 只含不存在的工作目录时也命中。
        let only_missing = vec![normalize_path(&missing_wt)];
        assert!(cache_contains_worktree(&tmp_cache, &only_missing));

        // 名字前缀相似的兄弟目录不误判。
        let only_sibling = vec![normalize_path(&sibling_wt)];
        assert!(!cache_contains_worktree(&tmp_cache, &only_sibling));

        let _ = fs::remove_dir_all(&base);
    }
}
