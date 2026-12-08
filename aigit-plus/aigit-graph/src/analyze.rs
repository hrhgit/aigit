//! 批量解析文件条目：读单文件 blob 缓存、按批次 `git cat-file --batch` 读未命中 blob 并多线程 tree-sitter 解析。

use crate::Result;
use crate::cache;
use crate::git::{Repo, TreeEntry};
use crate::graph::BuildOptions;
use crate::model::{BuildStats, FileGraph, Lang};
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

pub(crate) fn analyze_entries(
    repo: &Repo,
    entries: &[TreeEntry],
    opts: &BuildOptions,
    write_blobs: bool,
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
        if !write_blobs && !cache::has_blob_entries(repo.cache_dir(), opts.parser_version) {
            (HashMap::new(), unique_keys)
        } else {
            load_cached(repo.cache_dir(), &unique_keys, opts.parser_version, threads)
        };
    let hit_keys: HashSet<(String, Lang)> = analyzed.keys().cloned().collect();

    let parsed_blobs = missed.len();
    if !missed.is_empty() {
        let sample_blob = missed[0].0.clone();
        let any_written = parse_and_cache_misses(
            repo,
            &missed,
            opts.parser_version,
            threads,
            write_blobs,
            &mut analyzed,
        )?;
        if any_written {
            cache::maybe_gc_with(
                repo.cache_dir(),
                opts.parser_version,
                Some(&sample_blob),
                || repo.cache_policy().unwrap_or_default(),
            );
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

pub(crate) fn summarize_files(files: &BTreeMap<String, Arc<FileGraph>>) -> BuildStats {
    let parsed_files = files.values().filter(|f| f.is_ok()).count();
    let unknown_files = files.len() - parsed_files;
    BuildStats {
        total_files: files.len(),
        parsed_files,
        unknown_files,
        cache_hits: 0,
        cache_misses: 0,
        parsed_blobs: 0,
        snapshot_hit: false,
        snapshot_incremental: false,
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
    write_blobs: bool,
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
                if write_blobs
                    && cache::write(cache_dir, blob, lang, parser_version, &analysis).is_ok()
                {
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
                                if write_blobs
                                    && cache::write(
                                        cache_dir,
                                        blob,
                                        lang,
                                        parser_version,
                                        &analysis,
                                    )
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
