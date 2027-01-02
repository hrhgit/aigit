//! 文件分类声明的目录发现和块内私密文件检查。

use crate::Result;
use crate::find::{CacheCandidate, CacheProtection, CacheScope, CacheWhy, WorktreeScan};
use aigit_plugin_kit::fileclass::{Matcher, PathGroup, PathGroups, Rules};
use aigit_plugin_kit::platform::DiskMetadata;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

type DirectoryMatches = HashMap<Vec<u8>, bool>;

/// 同一轮发现共用隔离的 Git。只记规则原文和目录相对路径的匹配结果，
/// 目录是否存在、是否是链接和里面有哪些文件，仍按工作目录分别查。
#[derive(Default)]
pub(crate) struct DirectoryMatcher {
    pub git: Matcher,
    by_rules: Option<HashMap<Rules, DirectoryMatches>>,
}

impl DirectoryMatcher {
    pub(crate) fn for_worktrees(count: usize) -> Self {
        Self {
            git: Matcher::default(),
            by_rules: (count > 1).then(HashMap::new),
        }
    }

    fn matches(&mut self, rules: &Rules, paths: &[Vec<u8>]) -> Result<Vec<bool>> {
        let Some(by_rules) = &mut self.by_rules else {
            return self.git.matches(rules, paths);
        };
        let known = by_rules.entry(rules.clone()).or_default();
        let fresh: Vec<_> = paths
            .iter()
            .filter(|path| !known.contains_key(*path))
            .collect();
        let hits = self.git.matches(rules, &fresh)?;
        known.extend(fresh.into_iter().cloned().zip(hits));
        Ok(paths.iter().map(|path| known[path]).collect())
    }
}

fn append_components(path: &Path, rel: &mut Vec<u8>) {
    for part in path.components() {
        if !rel.is_empty() {
            rel.push(b'/');
        }
        rel.extend_from_slice(part.as_os_str().as_encoded_bytes());
    }
}

fn relative_bytes(root: &Path, path: &Path) -> Vec<u8> {
    let mut relative = Vec::new();
    let path = path.strip_prefix(root).expect("path under worktree");
    append_components(path, &mut relative);
    relative
}

/// 被忽略的目录已由 Git 找出。按层批量匹配，命中整个目录时无需再找内层。
pub(crate) fn declared_caches(
    root: &Path,
    dirs: &[String],
    rules: &Rules,
    matcher: &mut DirectoryMatcher,
    only_cache_at: Option<&Path>,
) -> Result<Vec<(String, CacheCandidate)>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let mut level: Vec<_> = dirs
        .iter()
        .map(|rel| root.join(rel))
        .filter(|path| only_cache_at.is_none_or(|target| target.starts_with(path)))
        .collect();
    let mut found = Vec::new();
    while !level.is_empty() {
        let rels: Vec<_> = level
            .iter()
            .map(|dir| {
                let mut rel = relative_bytes(root, dir);
                rel.push(b'/');
                rel
            })
            .collect();
        let hits = matcher.matches(rules, &rels)?;
        let mut next = Vec::new();
        for ((path, rel), hit) in level.into_iter().zip(rels).zip(hits) {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let is_symlink = meta.is_symlink();
            if hit && (meta.is_dir() || (is_symlink && path.is_dir())) {
                let rel = String::from_utf8_lossy(&rel[..rel.len() - 1]).into_owned();
                found.push((
                    rel,
                    CacheCandidate {
                        path,
                        why: CacheWhy::Declared,
                        scope: CacheScope::Worktree(root.to_path_buf()),
                        is_symlink,
                        has_worktree: false,
                        locked: false,
                        protection: None,
                    },
                ));
            } else if meta.is_dir() && !path.join(".git").exists() {
                if let Some(target) = only_cache_at {
                    let rel = target.strip_prefix(&path).expect("ancestor of target");
                    if let Some(part) = rel.components().next() {
                        next.push(path.join(part));
                    }
                } else {
                    for entry in fs::read_dir(path)? {
                        let entry = entry?;
                        if entry.file_type()?.is_dir() {
                            next.push(entry.path());
                        }
                    }
                }
            }
        }
        level = next;
    }
    Ok(found)
}

/// 只在这一块需要检查时收集路径，沿用树核对的遍历顺序。
pub(crate) struct PrivateFiles<'a> {
    prefix_len: usize,
    paths: PathGroup<'a>,
    relative: Vec<u8>,
    error: &'a mut Option<String>,
    complete: bool,
}

impl PrivateFiles<'_> {
    pub fn observe(&mut self, cache_relative: &Path, meta: Option<&DiskMetadata>) {
        match meta {
            Some(meta) if !meta.is_dir() && self.error.is_none() => {
                self.relative.truncate(self.prefix_len);
                append_components(cache_relative, &mut self.relative);
                if let Err(error) = self.paths.push(&self.relative) {
                    *self.error = Some(error.message);
                }
            }
            None => self.complete = false,
            _ => {}
        }
    }
}

/// 计量时顺便核对私密文件。声明匹配失败要保护同一工作目录内先前读过的块。
pub(crate) fn inspect<T>(
    wt: &mut WorktreeScan,
    rules: &Rules,
    matcher: &mut Matcher,
    only_cache_at: Option<&Path>,
    mut read: impl FnMut(&CacheCandidate, Option<&mut PrivateFiles<'_>>) -> Option<T>,
) -> Vec<Option<T>> {
    let mut results = Vec::with_capacity(wt.caches.len());
    let private = !rules.is_empty();
    let mut groups = PathGroups::default();
    for cache in &mut wt.caches {
        let mut files = if private && wt.declaration_error.is_none() {
            // 软链接和本次不查的块也要留一个空组，保持与缓存一一对应。
            let paths = groups.group();
            let check = !cache.is_symlink && only_cache_at.is_none_or(|path| path == cache.path);
            check.then(|| {
                let relative = relative_bytes(&wt.path, &cache.path);
                PrivateFiles {
                    prefix_len: relative.len(),
                    paths,
                    relative,
                    error: &mut wt.declaration_error,
                    complete: true,
                }
            })
        } else {
            None
        };
        let result = read(cache, files.as_mut());
        if cache.protection.is_none() && files.is_some_and(|f| !f.complete || result.is_none()) {
            cache.protection = Some(CacheProtection::Changed);
        }
        results.push(result);
    }
    if private && wt.declaration_error.is_none() {
        match groups.first_matches(matcher, rules) {
            Ok(files) => {
                for (cache, file) in wt.caches.iter_mut().zip(files) {
                    if let Some(path) = file {
                        cache.protection = Some(CacheProtection::Private(
                            String::from_utf8_lossy(&path).into_owned(),
                        ));
                    }
                }
            }
            Err(error) => wt.declaration_error = Some(error.message),
        }
    }
    if wt.declaration_error.is_some() {
        for cache in &mut wt.caches {
            cache.protection = Some(CacheProtection::DeclarationError);
        }
    }
    results
}
