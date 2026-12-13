//! 识别公共配置 `aigit.generated` 对应的生成物，并找出挡住 `prune` 的其它被忽略文件。

use crate::Result;
use crate::find::{self, CacheCandidate, IgnoredEntry};
use aigit_plugin_kit::git;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const PATHSPEC_CHUNK: usize = 256;

/// 工作目录里一条匹配 `aigit.generated` 且被 git 忽略的生成物条目。
#[derive(Debug, Clone)]
pub struct GeneratedEntry {
    pub rel: String,
    pub abs: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub pattern: String,
}

/// 在工作目录的被忽略项中找出匹配 `aigit.generated` 的生成物（跳过已认成缓存的目录）。
pub fn find_generated(
    wt: &Path,
    patterns: &[String],
    ignored_entries: &[IgnoredEntry],
    caches: &[CacheCandidate],
) -> Result<Vec<GeneratedEntry>> {
    if patterns.is_empty() || ignored_entries.is_empty() {
        return Ok(Vec::new());
    }
    let cache_paths: Vec<&Path> = caches.iter().map(|c| c.path.as_path()).collect();
    let scope_rels: Vec<&str> = ignored_entries
        .iter()
        .filter(|e| {
            !cache_paths
                .iter()
                .any(|cp| e.abs == *cp || e.abs.starts_with(cp))
        })
        .map(|e| e.rel.as_str())
        .collect();
    if scope_rels.is_empty() {
        return Ok(Vec::new());
    }

    let mut raw_records = Vec::new();
    for chunk in scope_rels.chunks(PATHSPEC_CHUNK) {
        let mut cmd = git::command(wt);
        cmd.args([
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "--ignored",
            "--directory",
            "-z",
        ]);
        for pat in patterns {
            cmd.args(["-x", pat]);
        }
        cmd.arg("--");
        cmd.args(chunk);
        let out = git::output(&mut cmd, None)?.checked(|| {
            format!(
                "git -C {} ls-files --others --ignored -x (aigit.generated)",
                wt.display()
            )
        })?;
        raw_records.extend(out.records());
    }

    let leaves = find::filter_leaf_entries(raw_records);
    let mut items: Vec<(String, GeneratedEntry)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in leaves {
        let is_slash = raw.ends_with('/');
        let rel = raw.trim_end_matches('/').to_string();
        if rel.is_empty() || !seen.insert(rel.clone()) {
            continue;
        }
        let abs = wt.join(&rel);
        if cache_paths
            .iter()
            .any(|cp| abs == *cp || abs.starts_with(cp))
        {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&abs) else {
            continue;
        };
        let is_symlink = meta.file_type().is_symlink();
        let is_dir = is_slash || meta.file_type().is_dir() || (is_symlink && abs.is_dir());
        let pattern = find::resolve_matched_pattern(wt, &rel, patterns);
        items.push((
            rel.clone(),
            GeneratedEntry {
                rel,
                abs,
                is_dir,
                is_symlink,
                pattern,
            },
        ));
    }
    Ok(dedup_nested_generated(items))
}

fn dedup_nested_generated(mut items: Vec<(String, GeneratedEntry)>) -> Vec<GeneratedEntry> {
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let mut kept_rels: Vec<String> = Vec::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for (rel, entry) in items {
        let nested = kept_rels.iter().any(|parent| {
            rel == *parent
                || (rel.len() > parent.len()
                    && rel.starts_with(parent.as_str())
                    && rel.as_bytes()[parent.len()] == b'/')
        });
        if !nested {
            kept_rels.push(rel);
            out.push(entry);
        }
    }
    out
}

/// 找出工作目录里既不是缓存也不是可删生成物的被忽略路径（相对工作目录根，按字典序去重）。
///
/// `generated` 是判断过有依据可删的生成物路径（见 `owned::judge`），`drill` 是缺依据的生成物文件，
/// 只用来让所在目录逐项报出、不整块报。
/// 绝不跟踪软链接；完全空的被忽略目录（没有任何文件或软链接）不拦人；
/// 包含子缓存或子生成物的被忽略目录（例如 `.claude/` 内有 `.claude/settings.json`）会下钻，
/// 只报里面非缓存、非生成物的项（例如 `.claude/secret.json`）。
pub fn find_blocking_ignored(
    wt: &Path,
    ignored_entries: &[IgnoredEntry],
    caches: &[CacheCandidate],
    generated: &[PathBuf],
    drill: &[PathBuf],
) -> Vec<String> {
    let mut allowed: Vec<&Path> = Vec::with_capacity(caches.len() + generated.len());
    for c in caches {
        if !c.is_symlink && !c.has_worktree {
            allowed.push(c.path.as_path());
        }
    }
    for g in generated {
        allowed.push(g.as_path());
    }

    let marks: Vec<&Path> = allowed
        .iter()
        .copied()
        .chain(drill.iter().map(PathBuf::as_path))
        .collect();
    let mut blocking = Vec::new();
    for entry in ignored_entries {
        if is_allowed(&entry.abs, &allowed) {
            continue;
        }
        if entry.is_symlink || !entry.is_dir {
            blocking.push(entry.rel.clone());
            continue;
        }
        let scope = Scope {
            allowed: &allowed,
            marks: &marks,
        };
        collect_blocking_in_dir(wt, &entry.abs, &entry.rel, &scope, &mut blocking);
    }
    blocking.sort();
    blocking.dedup();
    blocking
}

fn is_allowed(path: &Path, allowed: &[&Path]) -> bool {
    allowed.iter().any(|a| path == *a || path.starts_with(a))
}

/// 下钻时的两份清单：可删的路径，以及值得逐项报出的路径（可删的加缺依据的生成物）。
struct Scope<'a> {
    allowed: &'a [&'a Path],
    marks: &'a [&'a Path],
}

fn has_marked_descendant(dir: &Path, marks: &[&Path]) -> bool {
    marks.iter().any(|a| a != &dir && a.starts_with(dir))
}

fn collect_blocking_in_dir(
    wt: &Path,
    dir: &Path,
    rel: &str,
    scope: &Scope<'_>,
    out: &mut Vec<String>,
) {
    let allowed = scope.allowed;
    if !has_marked_descendant(dir, scope.marks) {
        if dir_has_any_non_dir(dir) {
            out.push(format!("{rel}/"));
        }
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        out.push(format!("{rel}/"));
        return;
    };
    let mut children: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        if is_allowed(&child, allowed) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&child) else {
            continue;
        };
        let child_rel = rel_display(wt, &child);
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            out.push(child_rel);
        } else {
            collect_blocking_in_dir(wt, &child, &child_rel, scope, out);
        }
    }
}

fn dir_has_any_non_dir(root: &Path) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            return true;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_dir() {
                stack.push(p);
            } else {
                return true;
            }
        }
    }
    false
}

fn rel_display(wt: &Path, path: &Path) -> String {
    path.strip_prefix(wt)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_wt(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aigit-disk-gen-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn blocking_ignored_drills_into_mixed_dirs_and_allows_pure_generated() {
        let wt = tmp_wt("mixed");
        fs::create_dir_all(wt.join(".claude")).unwrap();
        fs::write(wt.join(".claude/settings.json"), "{}").unwrap();
        fs::create_dir_all(wt.join(".agents/plugins/aigit-agent")).unwrap();
        fs::write(wt.join(".agents/plugins/aigit-agent/hooks.json"), "{}").unwrap();
        fs::create_dir_all(wt.join("empty_ignored")).unwrap();

        let ignored = vec![
            IgnoredEntry {
                rel: ".claude".into(),
                abs: wt.join(".claude"),
                is_dir: true,
                is_symlink: false,
            },
            IgnoredEntry {
                rel: ".agents".into(),
                abs: wt.join(".agents"),
                is_dir: true,
                is_symlink: false,
            },
            IgnoredEntry {
                rel: "empty_ignored".into(),
                abs: wt.join("empty_ignored"),
                is_dir: true,
                is_symlink: false,
            },
        ];
        let generated_entries = [
            GeneratedEntry {
                rel: ".claude/settings.json".into(),
                abs: wt.join(".claude/settings.json"),
                is_dir: false,
                is_symlink: false,
                pattern: ".claude/settings.json".into(),
            },
            GeneratedEntry {
                rel: ".agents/plugins/aigit-agent".into(),
                abs: wt.join(".agents/plugins/aigit-agent"),
                is_dir: true,
                is_symlink: false,
                pattern: ".agents/plugins/aigit-agent/".into(),
            },
        ];

        // 全是生成物或空目录 -> 不拦。
        let allowed: Vec<PathBuf> = generated_entries.iter().map(|g| g.abs.clone()).collect();
        assert!(find_blocking_ignored(&wt, &ignored, &[], &allowed, &[]).is_empty());

        // 往 .claude/ 里加一个非生成物文件 -> 只报 .claude/local.json。
        fs::write(wt.join(".claude/local.json"), "secret").unwrap();
        assert_eq!(
            find_blocking_ignored(&wt, &ignored, &[], &allowed, &[]),
            vec![".claude/local.json"]
        );

        let _ = fs::remove_dir_all(&wt);
    }
}
