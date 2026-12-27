//! 文件分类声明的目录发现和块内私密文件检查。

use crate::Result;
use crate::find::{CacheCandidate, CacheProtection, CacheScope, CacheWhy};
use aigit_plugin_kit::fileclass::{Matcher, Rules};
use std::fs;
use std::path::Path;

fn relative_bytes(root: &Path, path: &Path) -> Vec<u8> {
    let mut rel = Vec::new();
    for part in path
        .strip_prefix(root)
        .expect("path under worktree")
        .components()
    {
        if !rel.is_empty() {
            rel.push(b'/');
        }
        rel.extend_from_slice(part.as_os_str().as_encoded_bytes());
    }
    rel
}

/// 被忽略的目录已由 Git 找出。按层批量匹配，命中整个目录时无需再找内层。
pub(crate) fn declared_caches(
    root: &Path,
    dirs: &[String],
    rules: &Rules,
    matcher: &mut Matcher,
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

pub(crate) fn private_protection(
    root: &Path,
    cache: &CacheCandidate,
    rules: &Rules,
    matcher: &mut Matcher,
) -> Result<Option<CacheProtection>> {
    if rules.is_empty() || cache.is_symlink {
        return Ok(None);
    }
    let mut files = Vec::new();
    let mut complete = true;
    let measured = crate::measure::measure_observed(cache.clone(), |path, meta| match meta {
        Some(meta) if !meta.is_dir() => files.push(relative_bytes(root, path)),
        None => complete = false,
        _ => {}
    });
    let hits = matcher.matches(rules, &files)?;
    let private = files.iter().zip(hits).find_map(|(file, hit)| {
        hit.then(|| CacheProtection::Private(String::from_utf8_lossy(file).into_owned()))
    });
    Ok(private.or_else(|| (!complete || measured.is_none()).then_some(CacheProtection::Changed)))
}
