//! 建图：从 git 提交拼出整棵树的依赖图，优先命中 `<AIGIT_DIR>/graph/v<N>/trees/` 整树快照或从最近快照
//! 按 `git diff-tree` 增量更新，并维护写时复制分层倒排索引。

use crate::Result;
use crate::analyze::{analyze_entries, summarize_files};
use crate::cache;
use crate::git::{Repo, TreeEntry, is_full_oid};
use crate::index::LayeredIndex;
use crate::model::{BuildStats, FileGraph, Lang, normalize_path};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// 增量建图时最多尝试的最近快照候选数（防止旧树对象被 git GC 或损坏文件拖慢回退）。
const MAX_SNAPSHOT_CANDIDATES: usize = 4;
/// 增量建图单次变动不超过该阈值时，同时把变动 blob 写入单文件缓存供后续 `Graph::update` 复用。
const MAX_DELTA_BLOB_CACHE_WRITES: usize = 256;

/// 建图选项。
#[derive(Debug, Clone)]
pub struct BuildOptions {
    /// 写入和校验缓存时用的解析器版本号，默认 `crate::PARSER_VERSION`。
    pub parser_version: u32,
    /// 并行工作线程数；`None` 时按机器核数自动决定。
    pub threads: Option<usize>,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            parser_version: crate::PARSER_VERSION,
            threads: None,
        }
    }
}

/// 一个提交上的完整依赖图（含写时复制分层倒排索引：`update` 不复制基底倒排表）。
#[derive(Debug, Clone)]
pub struct Graph {
    pub commit: String,
    pub parser_version: u32,
    pub files: BTreeMap<String, Arc<FileGraph>>,
    pub stats: BuildStats,
    pub(crate) index: LayeredIndex,
}

impl Graph {
    /// 为某个提交（修订号或完整提交号）建图。
    pub fn build(repo: &Repo, commit: &str) -> Result<Self> {
        Self::build_with(repo, commit, &BuildOptions::default())
    }

    /// 为可选修订号建图（`None` 时默认主干 `refs/aigit/main`，无主干时退到 `HEAD`），
    /// 一次 git 调用拿到提交号与树号，供命令行等调用方避免重复解析修订号。
    pub fn build_opt(repo: &Repo, rev: Option<&str>) -> Result<Self> {
        let (commit, tree) = repo.resolve_commit_and_tree(rev)?;
        Self::build_resolved(repo, commit, tree, &BuildOptions::default())
    }

    /// 带选项建图。
    pub fn build_with(repo: &Repo, commit: &str, opts: &BuildOptions) -> Result<Self> {
        let (commit, tree) = repo.resolve_commit_and_tree(Some(commit))?;
        Self::build_resolved(repo, commit, tree, opts)
    }

    /// 供已拿到 `(commit, tree)` 的调用方直接建图，避免二次调用 git 解析修订号。
    ///
    /// 顺序：
    /// 1. 目标树快照精确命中 -> 一次顺序读直接返回；
    /// 2. 命中最近的基准树快照 -> `git diff-tree` 增量更新并落新树快照；
    /// 3. 全量 `ls-tree` 建图并落单份整树快照（不再把全仓库几万个文件散写为每文件 JSON）。
    pub(crate) fn build_resolved(
        repo: &Repo,
        commit: String,
        tree: String,
        opts: &BuildOptions,
    ) -> Result<Self> {
        let cache_dir = repo.cache_dir();
        if let Some(files) = cache::read_snapshot(cache_dir, &tree, opts.parser_version) {
            let mut stats = summarize_files(&files);
            stats.cache_hits = files.values().filter(|f| f.lang.is_some()).count();
            stats.snapshot_hit = true;
            return Ok(Self::from_files(commit, opts.parser_version, files, stats));
        }

        if let Some(graph) = try_build_from_nearest_snapshot(repo, &commit, &tree, opts)? {
            return Ok(graph);
        }

        let entries = repo.ls_tree(&tree)?;
        let (files, stats) = analyze_entries(repo, &entries, opts, false)?;
        if cache::write_snapshot(cache_dir, &tree, opts.parser_version, &files).is_ok() {
            cache::maybe_gc_with(cache_dir, opts.parser_version, None, || {
                repo.cache_policy().unwrap_or_default()
            });
        }
        Ok(Self::from_files(commit, opts.parser_version, files, stats))
    }

    /// 一张什么文件都没有的图：里面的文件都算“不知道”，用它的插件退回各自的保守做法。
    /// 给测试和不想建图的地方用。
    pub fn empty(commit: &str) -> Self {
        Self::from_files(
            commit.to_string(),
            crate::PARSER_VERSION,
            BTreeMap::new(),
            BuildStats::default(),
        )
    }

    /// 基于旧图增量更新到新提交：用 `git diff-tree` 只处理增删改的文件，未变文件共享 `Arc` 且按增量维护倒排索引。
    pub fn update(&self, repo: &Repo, new_commit: &str) -> Result<Self> {
        self.update_with(repo, new_commit, &BuildOptions::default())
    }

    /// 带选项增量更新（保留原图不变，未变文件与基底倒排表通过 `Arc` 共享）。
    pub fn update_with(&self, repo: &Repo, new_commit: &str, opts: &BuildOptions) -> Result<Self> {
        let mut next = self.clone();
        next.update_in_place_with(repo, new_commit, opts)?;
        Ok(next)
    }

    /// 原地增量更新到新提交（不克隆文件表和倒排索引骨架）。
    pub fn update_in_place(&mut self, repo: &Repo, new_commit: &str) -> Result<()> {
        self.update_in_place_with(repo, new_commit, &BuildOptions::default())
    }

    /// 带选项原地增量更新。
    pub fn update_in_place_with(
        &mut self,
        repo: &Repo,
        new_commit: &str,
        opts: &BuildOptions,
    ) -> Result<()> {
        // 调用方已传入规范 40/64 位十六进制提交号时省掉一次 `git rev-parse`，
        // 由后续 `diff-tree` 的 `<commit>^{commit}` 一并校验提交有效性与类型。
        let fast_oid = is_full_oid(new_commit);
        let new_commit = if fast_oid {
            new_commit.to_string()
        } else {
            repo.resolve_commit(Some(new_commit))?
        };
        if self.parser_version != opts.parser_version {
            *self = Self::build_with(repo, &new_commit, opts)?;
            return Ok(());
        }
        if new_commit == self.commit {
            self.stats.cache_hits = 0;
            self.stats.cache_misses = 0;
            self.stats.parsed_blobs = 0;
            self.stats.snapshot_hit = false;
            self.stats.snapshot_incremental = false;
            return Ok(());
        }

        let target = if fast_oid {
            format!("{new_commit}^{{commit}}")
        } else {
            new_commit.clone()
        };
        let deltas = repo.diff_tree(&self.commit, &target).map_err(|e| {
            if fast_oid
                && e.code == "git"
                && (e.message.contains("ambiguous argument")
                    || e.message.contains("unknown revision")
                    || e.message.contains("expected commit type")
                    || e.message.contains("bad object"))
            {
                crate::Error::new("no_commit", format!("找不到提交：{new_commit}"))
            } else {
                e
            }
        })?;
        let mut changed = Vec::new();
        let mut removed_paths = Vec::new();
        for d in deltas {
            match d.new_blob {
                Some(blob) => changed.push(TreeEntry { path: d.path, blob }),
                None => removed_paths.push(d.path),
            }
        }
        let (updated, delta_stats) = analyze_entries(repo, &changed, opts, true)?;

        let mut parsed_files = self.stats.parsed_files;
        let mut unknown_files = self.stats.unknown_files;

        for path in &removed_paths {
            if let Some(old_fg) = self.files.remove(path) {
                adjust_counts(&old_fg, false, &mut parsed_files, &mut unknown_files);
                self.index.apply_change(path, Some(old_fg), None);
            }
        }
        for (path, fg) in updated {
            let old_fg = self.files.remove(&path);
            if let Some(ref old) = old_fg {
                adjust_counts(old, false, &mut parsed_files, &mut unknown_files);
            }
            adjust_counts(&fg, true, &mut parsed_files, &mut unknown_files);
            self.index
                .apply_change(&path, old_fg, Some(Arc::clone(&fg)));
            self.files.insert(path, fg);
        }
        self.index.maybe_compact(&self.files);

        self.commit = new_commit;
        self.stats = BuildStats {
            total_files: self.files.len(),
            parsed_files,
            unknown_files,
            cache_hits: delta_stats.cache_hits,
            cache_misses: delta_stats.cache_misses,
            parsed_blobs: delta_stats.parsed_blobs,
            snapshot_hit: false,
            snapshot_incremental: false,
        };
        Ok(())
    }

    fn from_files(
        commit: String,
        parser_version: u32,
        files: BTreeMap<String, Arc<FileGraph>>,
        stats: BuildStats,
    ) -> Self {
        let index = LayeredIndex::from_files(&files);
        Self {
            commit,
            parser_version,
            files,
            stats,
            index,
        }
    }

    /// 查单个文件在图里的结果。
    pub fn file(&self, path: &str) -> Option<&FileGraph> {
        self.files.get(&normalize_path(path)).map(Arc::as_ref)
    }

    /// 图里所有标成“不知道”的文件。
    pub fn unknown_files(&self) -> Vec<&FileGraph> {
        self.files
            .values()
            .filter(|f| f.is_unknown())
            .map(Arc::as_ref)
            .collect()
    }
}

fn adjust_counts(fg: &FileGraph, add: bool, parsed_files: &mut usize, unknown_files: &mut usize) {
    let slot = if fg.is_ok() {
        parsed_files
    } else {
        unknown_files
    };
    if add {
        *slot += 1;
    } else {
        *slot = slot.saturating_sub(1);
    }
}

fn try_build_from_nearest_snapshot(
    repo: &Repo,
    commit: &str,
    target_tree: &str,
    opts: &BuildOptions,
) -> Result<Option<Graph>> {
    let cache_dir = repo.cache_dir();
    let candidates =
        cache::recent_snapshot_trees(cache_dir, opts.parser_version, MAX_SNAPSHOT_CANDIDATES);
    for base_tree in candidates {
        if base_tree == target_tree {
            continue;
        }
        // 先跑 `diff-tree` 确认基准树对象仍在 git 对象库里，避免白读一份不可 diff 的大快照。
        let Ok(deltas) = repo.diff_tree(&base_tree, target_tree) else {
            continue;
        };
        let Some(mut files) = cache::read_snapshot(cache_dir, &base_tree, opts.parser_version)
        else {
            continue;
        };

        let mut evicted: Vec<Arc<FileGraph>> = Vec::new();
        let mut changed: Vec<TreeEntry> = Vec::new();
        for d in deltas {
            match d.new_blob {
                None => {
                    if let Some(old) = files.remove(&d.path) {
                        evicted.push(old);
                    }
                }
                Some(blob) => {
                    // 仅改文件模式（如 chmod +x）而 blob 未变：直接沿用原记录。
                    if files.get(&d.path).is_some_and(|f| f.blob == blob) {
                        continue;
                    }
                    if let Some(old) = files.remove(&d.path) {
                        evicted.push(old);
                    }
                    changed.push(TreeEntry { path: d.path, blob });
                }
            }
        }

        let unchanged_supported = files.values().filter(|f| f.lang.is_some()).count();
        let (reused_hits, remaining) = reuse_snapshot_blobs(&mut files, &evicted, changed);
        let write_blobs = remaining.len() <= MAX_DELTA_BLOB_CACHE_WRITES;
        let (updated, delta_stats) = analyze_entries(repo, &remaining, opts, write_blobs)?;
        files.extend(updated);

        let mut stats = summarize_files(&files);
        stats.cache_hits = unchanged_supported + reused_hits + delta_stats.cache_hits;
        stats.cache_misses = delta_stats.cache_misses;
        stats.parsed_blobs = delta_stats.parsed_blobs;
        stats.snapshot_incremental = true;

        if cache::write_snapshot(cache_dir, target_tree, opts.parser_version, &files).is_ok() {
            cache::maybe_gc_with(cache_dir, opts.parser_version, None, || {
                repo.cache_policy().unwrap_or_default()
            });
        }
        return Ok(Some(Graph::from_files(
            commit.to_string(),
            opts.parser_version,
            files,
            stats,
        )));
    }
    Ok(None)
}

/// 增量建图时先在已加载的基准快照（含本轮删改移出的条目，覆盖重命名与复制）里按 `(blob, lang)` 复用，
/// 命中的直接写入 `files`，其余交给外层按单文件缓存与 tree-sitter 解析。
fn reuse_snapshot_blobs(
    files: &mut BTreeMap<String, Arc<FileGraph>>,
    evicted: &[Arc<FileGraph>],
    changed: Vec<TreeEntry>,
) -> (usize, Vec<TreeEntry>) {
    if changed.is_empty() {
        return (0, changed);
    }
    let wanted: HashSet<(&str, Lang)> = changed
        .iter()
        .filter_map(|e| Lang::from_path(&e.path).map(|l| (e.blob.as_str(), l)))
        .collect();
    if wanted.is_empty() {
        return (0, changed);
    }
    let mut reusable: HashMap<(String, Lang), Arc<FileGraph>> = HashMap::new();
    for fg in evicted.iter().chain(files.values()) {
        if let Some(lang) = fg.lang
            && wanted.contains(&(fg.blob.as_str(), lang))
        {
            reusable
                .entry((fg.blob.clone(), lang))
                .or_insert_with(|| Arc::clone(fg));
        }
    }
    if reusable.is_empty() {
        return (0, changed);
    }
    let mut reused_hits = 0usize;
    let mut remaining = Vec::with_capacity(changed.len());
    for e in changed {
        if let Some(lang) = Lang::from_path(&e.path)
            && let Some(src) = reusable.get(&(e.blob.clone(), lang))
        {
            files.insert(
                e.path.clone(),
                Arc::new(FileGraph {
                    path: e.path,
                    blob: src.blob.clone(),
                    lang: src.lang,
                    status: src.status,
                    reason: src.reason,
                    defs: src.defs.clone(),
                    refs: src.refs.clone(),
                }),
            );
            reused_hits += 1;
        } else {
            remaining.push(e);
        }
    }
    (reused_hits, remaining)
}
