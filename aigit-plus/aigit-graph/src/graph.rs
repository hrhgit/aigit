//! 建图：从 git 提交拼出整棵树的依赖图，按 `<AIGIT_DIR>/graph/` 缓存复用未变 blob，
//! 支持增量更新与多线程并行解析。

use crate::Result;
use crate::cache;
use crate::git::{Repo, TreeEntry, is_full_oid};
use crate::model::{BuildStats, FileGraph, Lang, normalize_path};
use crate::parse::{self, FileAnalysis};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use tree_sitter::Parser;

/// 单次 `git cat-file --batch` 最多一起读多少个 blob，控制峰值内存。
const BLOB_CHUNK: usize = 2048;

type BlobKey = (String, Lang);
type AnalysisMap = HashMap<BlobKey, FileAnalysis>;
type CacheShardResult = (Vec<(BlobKey, FileAnalysis)>, Vec<BlobKey>);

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

type IndexMap = HashMap<String, Arc<Vec<(String, usize)>>>;

/// 一个提交上的完整依赖图（含按名字建好的写时复制倒排索引）。
#[derive(Debug, Clone)]
pub struct Graph {
    pub commit: String,
    pub parser_version: u32,
    pub files: BTreeMap<String, Arc<FileGraph>>,
    pub stats: BuildStats,
    pub(crate) defs_by_name: IndexMap,
    pub(crate) refs_by_name: IndexMap,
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
    pub(crate) fn build_resolved(
        repo: &Repo,
        commit: String,
        tree: String,
        opts: &BuildOptions,
    ) -> Result<Self> {
        let entries = repo.ls_tree(&tree)?;
        let (files, stats) = analyze_entries(repo, &entries, opts)?;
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

    /// 带选项增量更新（保留原图不变，未变文件与未触及倒排桶通过 `Arc` 共享）。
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
        let (updated, delta_stats) = analyze_entries(repo, &changed, opts)?;

        let mut parsed_files = self.stats.parsed_files;
        let mut unknown_files = self.stats.unknown_files;
        let mut dirty_defs: HashSet<String> = HashSet::new();
        let mut dirty_refs: HashSet<String> = HashSet::new();

        for path in &removed_paths {
            if let Some(old_fg) = self.files.remove(path) {
                adjust_counts(&old_fg, false, &mut parsed_files, &mut unknown_files);
                remove_from_index(
                    &old_fg,
                    path,
                    &mut self.defs_by_name,
                    &mut self.refs_by_name,
                );
            }
        }
        for (path, fg) in updated {
            if let Some(old_fg) = self.files.remove(&path) {
                adjust_counts(&old_fg, false, &mut parsed_files, &mut unknown_files);
                remove_from_index(
                    &old_fg,
                    &path,
                    &mut self.defs_by_name,
                    &mut self.refs_by_name,
                );
            }
            adjust_counts(&fg, true, &mut parsed_files, &mut unknown_files);
            insert_into_index(
                &fg,
                &path,
                &mut self.defs_by_name,
                &mut self.refs_by_name,
                &mut dirty_defs,
                &mut dirty_refs,
            );
            self.files.insert(path, fg);
        }
        for name in dirty_defs {
            if let Some(arc) = self.defs_by_name.get_mut(&name) {
                Arc::make_mut(arc).sort();
            }
        }
        for name in dirty_refs {
            if let Some(arc) = self.refs_by_name.get_mut(&name) {
                Arc::make_mut(arc).sort();
            }
        }

        self.commit = new_commit;
        self.stats = BuildStats {
            total_files: self.files.len(),
            parsed_files,
            unknown_files,
            cache_hits: delta_stats.cache_hits,
            cache_misses: delta_stats.cache_misses,
            parsed_blobs: delta_stats.parsed_blobs,
        };
        Ok(())
    }

    fn from_files(
        commit: String,
        parser_version: u32,
        files: BTreeMap<String, Arc<FileGraph>>,
        stats: BuildStats,
    ) -> Self {
        let mut raw_defs: HashMap<String, Vec<(String, usize)>> = HashMap::new();
        let mut raw_refs: HashMap<String, Vec<(String, usize)>> = HashMap::new();
        for (path, fg) in &files {
            if !fg.is_ok() {
                continue;
            }
            for (idx, d) in fg.defs.iter().enumerate() {
                raw_defs
                    .entry(d.name.clone())
                    .or_default()
                    .push((path.clone(), idx));
            }
            for (idx, r) in fg.refs.iter().enumerate() {
                raw_refs
                    .entry(r.name.clone())
                    .or_default()
                    .push((path.clone(), idx));
            }
        }
        let defs_by_name = raw_defs
            .into_iter()
            .map(|(k, v)| (k, Arc::new(v)))
            .collect();
        let refs_by_name = raw_refs
            .into_iter()
            .map(|(k, v)| (k, Arc::new(v)))
            .collect();
        Self {
            commit,
            parser_version,
            files,
            stats,
            defs_by_name,
            refs_by_name,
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

fn remove_from_index(
    fg: &FileGraph,
    path: &str,
    defs_by_name: &mut IndexMap,
    refs_by_name: &mut IndexMap,
) {
    if !fg.is_ok() {
        return;
    }
    let def_names: HashSet<&str> = fg.defs.iter().map(|d| d.name.as_str()).collect();
    for name in def_names {
        let empty = if let Some(arc) = defs_by_name.get_mut(name) {
            let v = Arc::make_mut(arc);
            v.retain(|(p, _)| p != path);
            v.is_empty()
        } else {
            false
        };
        if empty {
            defs_by_name.remove(name);
        }
    }
    let ref_names: HashSet<&str> = fg.refs.iter().map(|r| r.name.as_str()).collect();
    for name in ref_names {
        let empty = if let Some(arc) = refs_by_name.get_mut(name) {
            let v = Arc::make_mut(arc);
            v.retain(|(p, _)| p != path);
            v.is_empty()
        } else {
            false
        };
        if empty {
            refs_by_name.remove(name);
        }
    }
}

fn insert_into_index(
    fg: &FileGraph,
    path: &str,
    defs_by_name: &mut IndexMap,
    refs_by_name: &mut IndexMap,
    dirty_defs: &mut HashSet<String>,
    dirty_refs: &mut HashSet<String>,
) {
    if !fg.is_ok() {
        return;
    }
    for (idx, d) in fg.defs.iter().enumerate() {
        let arc = defs_by_name
            .entry(d.name.clone())
            .or_insert_with(|| Arc::new(Vec::new()));
        Arc::make_mut(arc).push((path.to_string(), idx));
        dirty_defs.insert(d.name.clone());
    }
    for (idx, r) in fg.refs.iter().enumerate() {
        let arc = refs_by_name
            .entry(r.name.clone())
            .or_insert_with(|| Arc::new(Vec::new()));
        Arc::make_mut(arc).push((path.to_string(), idx));
        dirty_refs.insert(r.name.clone());
    }
}

fn analyze_entries(
    repo: &Repo,
    entries: &[TreeEntry],
    opts: &BuildOptions,
) -> Result<(BTreeMap<String, Arc<FileGraph>>, BuildStats)> {
    let mut files: BTreeMap<String, Arc<FileGraph>> = BTreeMap::new();
    let mut supported: Vec<(&TreeEntry, Lang)> = Vec::new();
    let mut unique_keys: Vec<(String, Lang)> = Vec::new();
    let mut seen_keys: HashSet<(String, Lang)> = HashSet::new();

    for e in entries {
        match Lang::from_path(&e.path) {
            Some(lang) => {
                supported.push((e, lang));
                let key = (e.blob.clone(), lang);
                if seen_keys.insert(key.clone()) {
                    unique_keys.push(key);
                }
            }
            None => {
                files.insert(
                    e.path.clone(),
                    Arc::new(FileGraph::unsupported(e.path.clone(), e.blob.clone())),
                );
            }
        }
    }

    let threads = worker_count(opts.threads);
    let (mut analyzed, missed) =
        load_cached(repo.cache_dir(), &unique_keys, opts.parser_version, threads);
    let hit_keys: HashSet<(String, Lang)> = analyzed.keys().cloned().collect();

    let parsed_blobs = missed.len();
    if !missed.is_empty() {
        let sample_blob = missed[0].0.clone();
        let any_written =
            parse_and_cache_misses(repo, &missed, opts.parser_version, threads, &mut analyzed)?;
        if any_written {
            cache::maybe_gc_with(repo.cache_dir(), opts.parser_version, &sample_blob, || {
                repo.cache_policy().unwrap_or_default()
            });
        }
    }

    let mut cache_hits = 0;
    let mut cache_misses = 0;
    for (e, lang) in supported {
        let key = (e.blob.clone(), lang);
        if hit_keys.contains(&key) {
            cache_hits += 1;
        } else {
            cache_misses += 1;
        }
        let analysis = &analyzed[&key];
        files.insert(
            e.path.clone(),
            Arc::new(FileGraph {
                path: e.path.clone(),
                blob: e.blob.clone(),
                lang: Some(lang),
                status: analysis.status,
                reason: analysis.reason,
                defs: analysis.defs.clone(),
                refs: analysis.refs.clone(),
            }),
        );
    }

    let mut stats = summarize_files(&files);
    stats.cache_hits = cache_hits;
    stats.cache_misses = cache_misses;
    stats.parsed_blobs = parsed_blobs;
    Ok((files, stats))
}

fn summarize_files(files: &BTreeMap<String, Arc<FileGraph>>) -> BuildStats {
    let parsed_files = files.values().filter(|f| f.is_ok()).count();
    let unknown_files = files.len() - parsed_files;
    BuildStats {
        total_files: files.len(),
        parsed_files,
        unknown_files,
        cache_hits: 0,
        cache_misses: 0,
        parsed_blobs: 0,
    }
}

fn worker_count(requested: Option<usize>) -> usize {
    requested
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(usize::from)
                .unwrap_or(1)
        })
        .max(1)
}

fn load_cached(
    cache_dir: &Path,
    keys: &[BlobKey],
    parser_version: u32,
    threads: usize,
) -> (AnalysisMap, Vec<BlobKey>) {
    if keys.len() < 128 || threads <= 1 {
        let mut hits = HashMap::new();
        let mut missed = Vec::new();
        for (blob, lang) in keys {
            match cache::read(cache_dir, blob, *lang, parser_version) {
                Some(a) => {
                    hits.insert((blob.clone(), *lang), a);
                }
                None => missed.push((blob.clone(), *lang)),
            }
        }
        return (hits, missed);
    }

    let chunk_size = keys.len().div_ceil(threads);
    let parts: Vec<CacheShardResult> = std::thread::scope(|s| {
        let handles: Vec<_> = keys
            .chunks(chunk_size)
            .map(|chunk| {
                s.spawn(move || {
                    let mut local_hits = Vec::new();
                    let mut local_miss = Vec::new();
                    for (blob, lang) in chunk {
                        match cache::read(cache_dir, blob, *lang, parser_version) {
                            Some(a) => local_hits.push(((blob.clone(), *lang), a)),
                            None => local_miss.push((blob.clone(), *lang)),
                        }
                    }
                    (local_hits, local_miss)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let mut hits = HashMap::new();
    let mut missed = Vec::new();
    for (lh, lm) in parts {
        hits.extend(lh);
        missed.extend(lm);
    }
    (hits, missed)
}

fn parse_and_cache_misses(
    repo: &Repo,
    missed: &[BlobKey],
    parser_version: u32,
    threads: usize,
    out: &mut AnalysisMap,
) -> Result<bool> {
    let cache_dir = repo.cache_dir();
    let mut any_written = false;
    for chunk in missed.chunks(BLOB_CHUNK) {
        let mut unique_oids: Vec<String> = Vec::new();
        let mut oid_idx: HashMap<&str, usize> = HashMap::new();
        for (blob, _) in chunk {
            if !oid_idx.contains_key(blob.as_str()) {
                oid_idx.insert(blob.as_str(), unique_oids.len());
                unique_oids.push(blob.clone());
            }
        }
        let blobs = repo.read_blobs(&unique_oids)?;
        let items: Vec<(&str, Lang, &[u8])> = chunk
            .iter()
            .map(|(blob, lang)| {
                (
                    blob.as_str(),
                    *lang,
                    blobs[oid_idx[blob.as_str()]].as_slice(),
                )
            })
            .collect();

        if items.len() < 16 || threads <= 1 {
            let mut parser = Parser::new();
            for (blob, lang, data) in items {
                let analysis = parse::parse_with_parser(&mut parser, lang, data);
                // 缓存落盘失败（例如只读仓库）降级为仅返回内存解析结果，不令只读查询失败。
                if cache::write(cache_dir, blob, lang, parser_version, &analysis).is_ok() {
                    any_written = true;
                }
                out.insert((blob.to_string(), lang), analysis);
            }
        } else {
            let per = items.len().div_ceil(threads);
            let results: Vec<(Vec<(BlobKey, FileAnalysis)>, bool)> = std::thread::scope(|s| {
                let handles: Vec<_> = items
                    .chunks(per)
                    .map(|slice| {
                        s.spawn(move || {
                            let mut parser = Parser::new();
                            let mut local = Vec::with_capacity(slice.len());
                            let mut wrote = false;
                            for &(blob, lang, data) in slice {
                                let analysis = parse::parse_with_parser(&mut parser, lang, data);
                                if cache::write(cache_dir, blob, lang, parser_version, &analysis)
                                    .is_ok()
                                {
                                    wrote = true;
                                }
                                local.push(((blob.to_string(), lang), analysis));
                            }
                            (local, wrote)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for (entries, wrote) in results {
                any_written |= wrote;
                for (k, v) in entries {
                    out.insert(k, v);
                }
            }
        }
    }
    Ok(any_written)
}
