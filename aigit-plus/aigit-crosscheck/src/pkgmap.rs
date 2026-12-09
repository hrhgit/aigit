//! Cargo 包依赖闭包与内容缓存：从提交树的 `Cargo.toml` 构建包依赖视图，
//! 按各 `Cargo.toml` 的 `(path, blob)` 列表缓存在 `<数据目录>/crosscheck/pkgmap.json`，
//! 内容未变时跳过 `git cat-file --batch` 与 TOML 解析。

use crate::git::Repo;
use aigit_graph::Graph;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const CACHE_FORMAT: u32 = 1;
static NEXT_CACHE_TMP: AtomicU64 = AtomicU64::new(0);

/// 一个带 `[package]` 的 Cargo 包。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct CargoPkg {
    /// `[package] name`（如 `"aigit-core"`）。
    pub(crate) pkg_name: String,
    /// Rust crate 标识符（`[lib] name` 或把 `-` 换成 `_` 的包名，如 `"aigit_core"`）。
    pub(crate) crate_ident: String,
    /// 直接依赖的包名集合（含 dependencies / dev-dependencies / build-dependencies / target.*）。
    pub(crate) dep_pkg_names: HashSet<String>,
    /// 直接依赖在源码里可见的 crate 标识符（含重命名别名）。
    pub(crate) dep_idents: HashSet<String>,
}

/// 磁盘缓存文件结构：仅存与 `Cargo.toml` 内容相关的包闭包，键为有序 `(path, blob)` 列表。
#[derive(Debug, Serialize, Deserialize)]
struct CachedCargoMap {
    format: u32,
    manifests: Vec<(String, String)>,
    cargo_pkgs: HashMap<String, CargoPkg>,
    dir_by_crate_ident: HashMap<String, String>,
    reachable: HashMap<String, HashSet<String>>,
}

/// 从提交树的 `Cargo.toml` 与包清单构建的包依赖视图。
#[derive(Debug, Clone, Default)]
pub struct PackageMap {
    roots: BTreeSet<String>,
    cargo_pkgs: HashMap<String, CargoPkg>,
    dir_by_crate_ident: HashMap<String, String>,
    /// 每个 Cargo 包目录可到达的全部 Cargo 包目录（含自身及传递依赖）。
    reachable: HashMap<String, HashSet<String>>,
}

impl PackageMap {
    /// 从主干图与仓库构建包依赖闭包；优先复用按 `Cargo.toml` blob 内容匹配的磁盘缓存。
    pub fn build(repo: &Repo, main: &str, graph: &Graph) -> Self {
        let roots = graph.package_roots();
        let mut manifests = Vec::new();
        let mut root_by_manifest = HashMap::new();
        for root in &roots {
            let manifest = if root.is_empty() {
                "Cargo.toml".to_string()
            } else {
                format!("{root}/Cargo.toml")
            };
            if let Some(fg) = graph.files.get(&manifest) {
                root_by_manifest.insert(manifest.clone(), root.clone());
                manifests.push((manifest, fg.blob.clone()));
            }
        }
        if manifests.is_empty() {
            return Self {
                roots,
                ..Self::default()
            };
        }
        if let Some(hit) = load_cache(repo, &manifests) {
            return Self {
                roots,
                cargo_pkgs: hit.cargo_pkgs,
                dir_by_crate_ident: hit.dir_by_crate_ident,
                reachable: hit.reachable,
            };
        }
        let cargo_paths: Vec<String> = manifests.iter().map(|(p, _)| p.clone()).collect();
        let files = repo.read_files(main, &cargo_paths).unwrap_or_default();
        let mut cargo_pkgs = HashMap::new();
        let mut dir_by_pkg_name = HashMap::new();
        let mut dir_by_crate_ident = HashMap::new();
        for (manifest, body) in files {
            let Some(root) = root_by_manifest.get(&manifest) else {
                continue;
            };
            if let Some(pkg) = parse_cargo_toml(&body) {
                dir_by_pkg_name.insert(pkg.pkg_name.clone(), root.clone());
                dir_by_crate_ident.insert(pkg.crate_ident.clone(), root.clone());
                cargo_pkgs.insert(root.clone(), pkg);
            }
        }
        let reachable = compute_reachable(&cargo_pkgs, &dir_by_pkg_name);
        save_cache(
            repo,
            &CachedCargoMap {
                format: CACHE_FORMAT,
                manifests,
                cargo_pkgs: cargo_pkgs.clone(),
                dir_by_crate_ident: dir_by_crate_ident.clone(),
                reachable: reachable.clone(),
            },
        );
        Self {
            roots,
            cargo_pkgs,
            dir_by_crate_ident,
            reachable,
        }
    }

    /// 文件所在的包目录（复用 `aigit_graph::Graph::package_of`）。
    pub fn package_of(&self, path: &str) -> String {
        Graph::package_of(&self.roots, path)
    }

    /// `from_pkg` 是否能（直接或传递）依赖到 `to_pkg`。
    /// 两者任一不是已解析的 Cargo 包时保守返回 `true`。
    pub fn pkg_reaches(&self, from_pkg: &str, to_pkg: &str) -> bool {
        if from_pkg == to_pkg {
            return true;
        }
        if !self.cargo_pkgs.contains_key(from_pkg) || !self.cargo_pkgs.contains_key(to_pkg) {
            return true;
        }
        self.reachable
            .get(from_pkg)
            .is_some_and(|set| set.contains(to_pkg))
    }

    /// 已知工作区 crate 标识符对应的包目录。
    pub fn crate_dir_for_ident(&self, ident: &str) -> Option<&str> {
        self.dir_by_crate_ident.get(ident).map(String::as_str)
    }

    /// 已知工作区包目录对应的 Rust crate 标识符（`[lib] name` 或把 `-` 换成 `_` 的包名）。
    pub fn crate_ident_of(&self, pkg_dir: &str) -> Option<&str> {
        self.cargo_pkgs.get(pkg_dir).map(|p| p.crate_ident.as_str())
    }

    /// `ident` 是否是 `pkg_dir` 在 `Cargo.toml` 里声明的外部（非工作区）依赖名。
    pub(crate) fn is_external_dep_ident(&self, pkg_dir: &str, ident: &str) -> bool {
        if self.dir_by_crate_ident.contains_key(ident) {
            return false;
        }
        self.cargo_pkgs
            .get(pkg_dir)
            .is_some_and(|p| p.dep_idents.contains(ident))
    }
}

/// 缓存文件路径：`<数据目录>/crosscheck/pkgmap.json`。
pub fn cache_path(repo: &Repo) -> PathBuf {
    repo.state_dir.join("pkgmap.json")
}

fn load_cache(repo: &Repo, manifests: &[(String, String)]) -> Option<CachedCargoMap> {
    let bytes = fs::read(cache_path(repo)).ok()?;
    let cached: CachedCargoMap = serde_json::from_slice(&bytes).ok()?;
    if cached.format != CACHE_FORMAT || cached.manifests != manifests {
        return None;
    }
    Some(cached)
}

/// 原子写盘（临时文件换名）；缓存丢失或不可写时降级仅返回内存结果，不做 fsync。
fn save_cache(repo: &Repo, cached: &CachedCargoMap) {
    let Ok(bytes) = serde_json::to_vec(cached) else {
        return;
    };
    if fs::create_dir_all(&repo.state_dir).is_err() {
        return;
    }
    let tmp = repo.state_dir.join(format!(
        "pkgmap.json.{}.{}.tmp",
        std::process::id(),
        NEXT_CACHE_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    if fs::write(&tmp, &bytes).is_err() {
        let _ = fs::remove_file(&tmp);
        return;
    }
    if fs::rename(&tmp, cache_path(repo)).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn compute_reachable(
    cargo_pkgs: &HashMap<String, CargoPkg>,
    dir_by_pkg_name: &HashMap<String, String>,
) -> HashMap<String, HashSet<String>> {
    let mut out = HashMap::new();
    for start in cargo_pkgs.keys() {
        let mut seen = HashSet::new();
        let mut queue = VecDeque::new();
        seen.insert(start.clone());
        queue.push_back(start.clone());
        while let Some(cur) = queue.pop_front() {
            let Some(pkg) = cargo_pkgs.get(&cur) else {
                continue;
            };
            for dep_name in &pkg.dep_pkg_names {
                if let Some(dep_dir) = dir_by_pkg_name.get(dep_name)
                    && seen.insert(dep_dir.clone())
                {
                    queue.push_back(dep_dir.clone());
                }
            }
        }
        out.insert(start.clone(), seen);
    }
    out
}

/// 轻量解析 `Cargo.toml` 的 `[package]`、`[lib]` 与各类 `*dependencies` 节。
fn parse_cargo_toml(body: &str) -> Option<CargoPkg> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Sec {
        Other,
        Package,
        Lib,
        Deps,
    }
    let mut sec = Sec::Other;
    let mut pkg_name = None;
    let mut lib_name = None;
    let mut dep_pkg_names = HashSet::new();
    let mut dep_idents = HashSet::new();
    let mut current_dep_key: Option<String> = None;

    for raw in body.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let header = header.trim();
            if header.starts_with('[') {
                sec = Sec::Other;
                current_dep_key = None;
                continue;
            }
            current_dep_key = None;
            if header == "package" {
                sec = Sec::Package;
            } else if header == "lib" {
                sec = Sec::Lib;
            } else if is_dep_section(header) {
                sec = Sec::Deps;
            } else if let Some(dep_key) = dep_table_entry(header) {
                sec = Sec::Deps;
                dep_idents.insert(dep_key.replace('-', "_"));
                dep_pkg_names.insert(dep_key.clone());
                current_dep_key = Some(dep_key);
            } else {
                sec = Sec::Other;
            }
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            continue;
        };
        let key = lhs.trim();
        let val = rhs.trim();
        match sec {
            Sec::Package if key == "name" => {
                pkg_name = parse_toml_string(val);
            }
            Sec::Lib if key == "name" => {
                lib_name = parse_toml_string(val);
            }
            Sec::Deps => {
                if current_dep_key.is_some() {
                    if key == "package"
                        && let Some(actual) = parse_toml_string(val)
                    {
                        dep_pkg_names.insert(actual);
                    }
                } else {
                    let dep_key = key
                        .split('.')
                        .next()
                        .unwrap_or(key)
                        .trim()
                        .trim_matches('"');
                    if !dep_key.is_empty() {
                        dep_idents.insert(dep_key.replace('-', "_"));
                        let actual =
                            extract_inline_package(val).unwrap_or_else(|| dep_key.to_string());
                        dep_pkg_names.insert(actual);
                    }
                }
            }
            _ => {}
        }
    }

    let pkg_name = pkg_name?;
    let crate_ident = lib_name.unwrap_or_else(|| pkg_name.replace('-', "_"));
    Some(CargoPkg {
        pkg_name,
        crate_ident,
        dep_pkg_names,
        dep_idents,
    })
}

fn is_dep_section(header: &str) -> bool {
    matches!(
        header,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    ) || (header.starts_with("target.")
        && (header.ends_with(".dependencies")
            || header.ends_with(".dev-dependencies")
            || header.ends_with(".build-dependencies")))
}

/// 解析 `[dependencies.foo]` / `[dev-dependencies.foo]` 这类表头里的依赖名。
fn dep_table_entry(header: &str) -> Option<String> {
    for prefix in ["dependencies.", "dev-dependencies.", "build-dependencies."] {
        if let Some(rest) = header.strip_prefix(prefix) {
            let name = rest.split('.').next()?.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_str = None;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match in_str {
            Some(q) => {
                if q == b'"' && bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    in_str = None;
                }
            }
            None => {
                if bytes[i] == b'#' {
                    return &line[..i];
                }
                if matches!(bytes[i], b'"' | b'\'') {
                    in_str = Some(bytes[i]);
                }
            }
        }
        i += 1;
    }
    line
}

fn parse_toml_string(val: &str) -> Option<String> {
    let val = val.trim();
    val.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .map(str::to_string)
}

fn extract_inline_package(val: &str) -> Option<String> {
    let inner = val.trim().strip_prefix('{')?.strip_suffix('}')?;
    for part in inner.split(',') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim() == "package" {
            return parse_toml_string(v);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cargo_toml_extracts_package_lib_and_deps() {
        let toml = r#"
[package]
name = "aigit-crosscheck"

[dependencies]
aigit-plugin-kit = { path = "../aigit-plugin-kit" }
graph_alias = { package = "aigit-graph", path = "../aigit-graph" }
serde.workspace = true

[dev-dependencies]
proptest = "1"
"#;
        let pkg = parse_cargo_toml(toml).unwrap();
        assert_eq!(pkg.pkg_name, "aigit-crosscheck");
        assert_eq!(pkg.crate_ident, "aigit_crosscheck");
        assert!(pkg.dep_pkg_names.contains("aigit-plugin-kit"));
        assert!(pkg.dep_pkg_names.contains("aigit-graph"));
        assert!(pkg.dep_pkg_names.contains("serde"));
        assert!(pkg.dep_pkg_names.contains("proptest"));
        assert!(pkg.dep_idents.contains("graph_alias"));
    }
}
