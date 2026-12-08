//! 建图：从 git 提交拼出整棵树的依赖图，按 `<AIGIT_DIR>/graph/` 缓存复用未变 blob，
//! 支持增量更新与多线程并行解析。

use crate::Result;
use crate::cache;
use crate::git::{Repo, TreeEntry};
use crate::model::{BuildStats, FileGraph, Lang, normalize_path};
use crate::parse::{self, FileAnalysis};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use tree_sitter::Parser;

/// 单次 `git cat-file --batch` 最多一起读多少个 blob，控制峰值内存。
const BLOB_CHUNK: usize = 2048;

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

/// 一个提交上的完整依赖图（含按名字建好的倒排索引）。
#[derive(Debug, Clone)]
pub struct Graph {
    pub commit: String,
    pub parser_version: u32,
    pub files: BTreeMap<String, FileGraph>,
    pub stats: BuildStats,
    pub(crate) defs_by_name: HashMap<String, Vec<(String, usize)>>,
    pub(crate) refs_by_name: HashMap<String, Vec<(String, usize)>>,
}

impl Graph {
    /// 为某个提交（修订号或完整提交号）建图。
    pub fn build(repo: &Repo, commit: &str) -> Result<Self> {
        Self::build_with(repo, commit, &BuildOptions::default())
    }

    /// 带选项建图。
    pub fn build_with(repo: &Repo, commit: &str, opts: &BuildOptions) -> Result<Self> {
        let commit = repo.resolve_commit(Some(commit))?;
        let entries = repo.ls_tree(&commit)?;
        let (files, stats) = analyze_entries(repo, &entries, opts)?;
        Ok(Self::from_files(commit, opts.parser_version, files, stats))
    }

    /// 基于旧图增量更新到新提交：用 `git diff-tree` 只处理增删改的文件，未变文件直接复用。
    pub fn update(&self, repo: &Repo, new_commit: &str) -> Result<Self> {
        self.update_with(repo, new_commit, &BuildOptions::default())
    }

    /// 带选项增量更新。
    pub fn update_with(&self, repo: &Repo, new_commit: &str, opts: &BuildOptions) -> Result<Self> {
        let new_commit = repo.resolve_commit(Some(new_commit))?;
        if self.parser_version != opts.parser_version {
            return Self::build_with(repo, &new_commit, opts);
        }
        if new_commit == self.commit {
            let mut stats = self.stats.clone();
            stats.cache_hits = 0;
            stats.cache_misses = 0;
            stats.parsed_blobs = 0;
            return Ok(Self::from_files(
                new_commit,
                opts.parser_version,
                self.files.clone(),
                stats,
            ));
        }

        let deltas = repo.diff_tree(&self.commit, &new_commit)?;
        let mut files = self.files.clone();
        let mut changed = Vec::new();
        for d in deltas {
            match d.new_blob {
                Some(blob) => changed.push(TreeEntry { path: d.path, blob }),
                None => {
                    files.remove(&d.path);
                }
            }
        }
        let (updated, delta_stats) = analyze_entries(repo, &changed, opts)?;
        for (path, fg) in updated {
            files.insert(path, fg);
        }
        let mut stats = summarize_files(&files);
        stats.cache_hits = delta_stats.cache_hits;
        stats.cache_misses = delta_stats.cache_misses;
        stats.parsed_blobs = delta_stats.parsed_blobs;
        Ok(Self::from_files(new_commit, opts.parser_version, files, stats))
    }

    fn from_files(
        commit: String,
        parser_version: u32,
        files: BTreeMap<String, FileGraph>,
        stats: BuildStats,
    ) -> Self {
        let mut defs_by_name: HashMap<String, Vec<(String, usize)>> = HashMap::new();
        let mut refs_by_name: HashMap<String, Vec<(String, usize)>> = HashMap::new();
        for (path, fg) in &files {
            if !fg.is_ok() {
                continue;
            }
            for (idx, d) in fg.defs.iter().enumerate() {
                defs_by_name
                    .entry(d.name.clone())
                    .or_default()
                    .push((path.clone(), idx));
            }
            for (idx, r) in fg.refs.iter().enumerate() {
                refs_by_name
                    .entry(r.name.clone())
                    .or_default()
                    .push((path.clone(), idx));
            }
        }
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
        self.files.get(&normalize_path(path))
    }

    /// 图里所有标成“不知道”的文件。
    pub fn unknown_files(&self) -> Vec<&FileGraph> {
        self.files.values().filter(|f| f.is_unknown()).collect()
    }
}

fn analyze_entries(
    repo: &Repo,
    entries: &[TreeEntry],
    opts: &BuildOptions,
) -> Result<(BTreeMap<String, FileGraph>, BuildStats)> {
    let mut files = BTreeMap::new();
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
                    FileGraph::unsupported(e.path.clone(), e.blob.clone()),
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
        parse_and_cache_misses(
            repo,
            &missed,
            opts.parser_version,
            threads,
            &mut analyzed,
        )?;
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
            FileGraph {
                path: e.path.clone(),
                blob: e.blob.clone(),
                lang: Some(lang),
                status: analysis.status,
                reason: analysis.reason,
                defs: analysis.defs.clone(),
                refs: analysis.refs.clone(),
            },
        );
    }

    let mut stats = summarize_files(&files);
    stats.cache_hits = cache_hits;
    stats.cache_misses = cache_misses;
    stats.parsed_blobs = parsed_blobs;
    Ok((files, stats))
}

fn summarize_files(files: &BTreeMap<String, FileGraph>) -> BuildStats {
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
    keys: &[(String, Lang)],
    parser_version: u32,
    threads: usize,
) -> (HashMap<(String, Lang), FileAnalysis>, Vec<(String, Lang)>) {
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
    let parts: Vec<(Vec<((String, Lang), FileAnalysis)>, Vec<(String, Lang)>)> =
        std::thread::scope(|s| {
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
    missed: &[(String, Lang)],
    parser_version: u32,
    threads: usize,
    out: &mut HashMap<(String, Lang), FileAnalysis>,
) -> Result<()> {
    let cache_dir = repo.cache_dir();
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
                cache::write(cache_dir, blob, lang, parser_version, &analysis)?;
                out.insert((blob.to_string(), lang), analysis);
            }
        } else {
            let per = items.len().div_ceil(threads);
            let results: Vec<Result<Vec<((String, Lang), FileAnalysis)>>> =
                std::thread::scope(|s| {
                    let handles: Vec<_> = items
                        .chunks(per)
                        .map(|slice| {
                            s.spawn(move || {
                                let mut parser = Parser::new();
                                let mut local = Vec::with_capacity(slice.len());
                                for &(blob, lang, data) in slice {
                                    let analysis =
                                        parse::parse_with_parser(&mut parser, lang, data);
                                    cache::write(
                                        cache_dir,
                                        blob,
                                        lang,
                                        parser_version,
                                        &analysis,
                                    )?;
                                    local.push(((blob.to_string(), lang), analysis));
                                }
                                Ok(local)
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().unwrap()).collect()
                });
            for res in results {
                for (k, v) in res? {
                    out.insert(k, v);
                }
            }
        }
    }
    Ok(())
}
