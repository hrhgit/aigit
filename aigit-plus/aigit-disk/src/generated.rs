//! 识别生成物（公共配置 `aigit.generated` 与工作目录自己的生成物清单 `aigit-generated.json`），
//! 并找出挡住 `prune` 的其它被忽略文件。

use crate::Result;
use crate::find::{self, CacheCandidate, IgnoredEntry};
use crate::owned as disk_owned;
use aigit_plugin_kit::git;
use aigit_plugin_kit::owned as kit_owned;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const PATHSPEC_CHUNK: usize = 256;

/// 工作目录里一条被 git 忽略的生成物条目（来自 `aigit.generated` 或本目录的生成物清单）。
#[derive(Debug, Clone)]
pub struct GeneratedEntry {
    pub rel: String,
    pub abs: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub pattern: String,
}

/// 在工作目录的被忽略项中找出生成物（跳过已认成缓存的目录）：
/// 同时识别公共配置 `aigit.generated` 和本工作目录绑定清单（`aigit-generated.json`）登记的路径。
pub fn find_generated(
    wt: &Path,
    patterns: &[String],
    ignored_entries: &[IgnoredEntry],
    caches: &[CacheCandidate],
) -> Result<Vec<GeneratedEntry>> {
    if ignored_entries.is_empty() {
        return Ok(Vec::new());
    }
    let cache_paths: Vec<&Path> = caches.iter().map(|c| c.path.as_path()).collect();
    let scope_entries: Vec<&IgnoredEntry> = ignored_entries
        .iter()
        .filter(|e| !is_under_any(&e.abs, &cache_paths))
        .collect();
    if scope_entries.is_empty() {
        return Ok(Vec::new());
    }

    let mut items: Vec<(String, GeneratedEntry)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    if !patterns.is_empty() {
        collect_config_generated(
            wt,
            patterns,
            &scope_entries,
            &cache_paths,
            &mut seen,
            &mut items,
        )?;
    }
    collect_manifest_generated(wt, &scope_entries, &cache_paths, &mut seen, &mut items);
    Ok(dedup_nested_generated(items))
}

fn collect_config_generated(
    wt: &Path,
    patterns: &[String],
    scope_entries: &[&IgnoredEntry],
    cache_paths: &[&Path],
    seen: &mut HashSet<String>,
    items: &mut Vec<(String, GeneratedEntry)>,
) -> Result<()> {
    let scope_rels: Vec<&str> = scope_entries.iter().map(|e| e.rel.as_str()).collect();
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

    for raw in find::filter_leaf_entries(raw_records) {
        let is_slash = raw.ends_with('/');
        let rel = raw.trim_end_matches('/').to_string();
        if rel.is_empty() || !seen.insert(rel.clone()) {
            continue;
        }
        let abs = wt.join(&rel);
        if is_under_any(&abs, cache_paths) {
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
    Ok(())
}

/// 从本工作目录绑定的 `aigit-generated.json` 汇集被忽略的生成物候选（不展开通配符、不跟软链接）。
fn collect_manifest_generated(
    wt: &Path,
    scope_entries: &[&IgnoredEntry],
    cache_paths: &[&Path],
    seen: &mut HashSet<String>,
    items: &mut Vec<(String, GeneratedEntry)>,
) {
    let Some(manifest) = kit_owned::load_bound(wt) else {
        return;
    };
    for raw_root in manifest.roots() {
        let norm = disk_owned::norm_rel(&raw_root);
        if !is_safe_rel(&norm) {
            continue;
        }
        let covered = scope_entries.iter().any(|e| {
            e.rel == norm || (e.is_dir && !e.is_symlink && disk_owned::within(&norm, &e.rel))
        });
        if covered {
            push_manifest_root(wt, &norm, &raw_root, cache_paths, seen, items);
            continue;
        }
        for e in scope_entries {
            if !disk_owned::within(&e.rel, &norm) || e.rel == norm {
                continue;
            }
            if !kit_owned::parents_real(wt, &e.rel) || !seen.insert(e.rel.clone()) {
                continue;
            }
            items.push((
                e.rel.clone(),
                GeneratedEntry {
                    rel: e.rel.clone(),
                    abs: e.abs.clone(),
                    is_dir: e.is_dir,
                    is_symlink: e.is_symlink,
                    pattern: raw_root.clone(),
                },
            ));
        }
    }
}

fn push_manifest_root(
    wt: &Path,
    norm: &str,
    raw_root: &str,
    cache_paths: &[&Path],
    seen: &mut HashSet<String>,
    items: &mut Vec<(String, GeneratedEntry)>,
) {
    if !kit_owned::parents_real(wt, norm) {
        return;
    }
    let abs = wt.join(norm);
    if is_under_any(&abs, cache_paths) {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return;
    };
    if !seen.insert(norm.to_string()) {
        return;
    }
    let is_symlink = meta.file_type().is_symlink();
    let is_dir = meta.file_type().is_dir() || (is_symlink && abs.is_dir());
    items.push((
        norm.to_string(),
        GeneratedEntry {
            rel: norm.to_string(),
            abs,
            is_dir,
            is_symlink,
            pattern: raw_root.to_string(),
        },
    ));
}

fn is_under_any(path: &Path, parents: &[&Path]) -> bool {
    parents.iter().any(|p| path == *p || path.starts_with(p))
}

fn is_safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\\')
        && rel
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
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

    #[test]
    fn find_generated_reads_bound_manifest_without_config_and_stays_anchored() {
        let wt = tmp_wt("manifest-cand");
        assert!(
            std::process::Command::new("git")
                .current_dir(&wt)
                .args(["init", "-q"])
                .status()
                .unwrap()
                .success()
        );
        fs::create_dir_all(wt.join(".claude")).unwrap();
        fs::write(wt.join(".claude/settings.json"), "{}").unwrap();
        fs::create_dir_all(wt.join("gen")).unwrap();
        fs::write(wt.join("gen/a.txt"), "ok").unwrap();
        fs::create_dir_all(wt.join("sub/gen")).unwrap();
        fs::write(wt.join("sub/gen/secret.txt"), "keep").unwrap();

        let files = vec![
            kit_owned::OwnedFile {
                path: ".claude/settings.json".into(),
                kind: "file".into(),
                digest: kit_owned::bytes_digest(b"{}"),
                root: ".claude/settings.json".into(),
                owner: "setup".into(),
            },
            kit_owned::OwnedFile {
                path: "gen/a.txt".into(),
                kind: "file".into(),
                digest: kit_owned::bytes_digest(b"ok"),
                root: "gen/".into(),
                owner: "other".into(),
            },
            kit_owned::OwnedFile {
                path: "../escape".into(),
                kind: "file".into(),
                digest: kit_owned::bytes_digest(b"x"),
                root: "../escape".into(),
                owner: "other".into(),
            },
        ];
        kit_owned::save(&wt, "setup", files).unwrap();

        let ignored = vec![
            IgnoredEntry {
                rel: ".claude".into(),
                abs: wt.join(".claude"),
                is_dir: true,
                is_symlink: false,
            },
            IgnoredEntry {
                rel: "gen".into(),
                abs: wt.join("gen"),
                is_dir: true,
                is_symlink: false,
            },
            IgnoredEntry {
                rel: "sub/gen".into(),
                abs: wt.join("sub/gen"),
                is_dir: true,
                is_symlink: false,
            },
        ];

        // aigit.generated 为空时仍能从绑定清单识别，且不会误匹配 sub/gen 或 ../escape。
        let found = find_generated(&wt, &[], &ignored, &[]).unwrap();
        let rels: Vec<&str> = found.iter().map(|g| g.rel.as_str()).collect();
        assert_eq!(rels, vec![".claude/settings.json", "gen"]);

        // 换成绑定到其它路径的清单 -> 不识别。
        let wrong = kit_owned::Manifest::new(&wt.join("elsewhere"), vec![]);
        let manifest_path = kit_owned::manifest_path(&wt).unwrap();
        fs::write(&manifest_path, serde_json::to_vec(&wrong).unwrap()).unwrap();
        assert!(find_generated(&wt, &[], &ignored, &[]).unwrap().is_empty());

        let _ = fs::remove_dir_all(&wt);
    }
}
