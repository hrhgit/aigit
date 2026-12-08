//! 符号解析与消歧：区分方法调用与自由函数、按语言家族/Rust crate 路径/Cargo 依赖边界和可见性
//! 判断一处引用是否可能指向某个定义，避免跨 crate 与标准库方法同名误报（如 `std::fs::File::try_lock()`
//! 撞上另一 crate 里自定义函数 `try_lock`）。

use crate::git::Repo;
use aigit_graph::{DefKind, Graph, Lang, RefForm, RefKind};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

/// Rust 标准库内置 crate 名：只要工作区里没有同名包，带此前缀的限定路径一定不指向仓内定义。
const RUST_STD_CRATES: &[&str] = &["std", "core", "alloc", "proc_macro", "test"];

/// 一个带 `[package]` 的 Cargo 包。
#[derive(Debug, Clone, Default)]
struct CargoPkg {
    /// `[package] name`（如 `"aigit-core"`）。
    pkg_name: String,
    /// Rust crate 标识符（`[lib] name` 或把 `-` 换成 `_` 的包名，如 `"aigit_core"`）。
    crate_ident: String,
    /// 直接依赖的包名集合（含 dependencies / dev-dependencies / build-dependencies / target.*）。
    dep_pkg_names: HashSet<String>,
    /// 直接依赖在源码里可见的 crate 标识符（含重命名别名）。
    dep_idents: HashSet<String>,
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
    /// 从主干图与仓库读取全部 `Cargo.toml`，构建包依赖闭包。
    pub fn build(repo: &Repo, main: &str, graph: &Graph) -> Self {
        let roots = graph.package_roots();
        let mut cargo_paths = Vec::new();
        let mut root_by_manifest = HashMap::new();
        for root in &roots {
            let manifest = if root.is_empty() {
                "Cargo.toml".to_string()
            } else {
                format!("{root}/Cargo.toml")
            };
            if graph.files.contains_key(&manifest) {
                root_by_manifest.insert(manifest.clone(), root.clone());
                cargo_paths.push(manifest);
            }
        }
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

    /// `ident` 是否是 `pkg_dir` 在 `Cargo.toml` 里声明的外部（非工作区）依赖名。
    fn is_external_dep_ident(&self, pkg_dir: &str, ident: &str) -> bool {
        if self.dir_by_crate_ident.contains_key(ident) {
            return false;
        }
        self.cargo_pkgs
            .get(pkg_dir)
            .is_some_and(|p| p.dep_idents.contains(ident))
    }
}

/// 一处被删或被改签名的定义摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefInfo<'a> {
    pub path: &'a str,
    pub kind: DefKind,
    pub signature: &'a str,
    pub container: Option<&'a str>,
}

/// 一处引用摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefInfo<'a> {
    pub path: &'a str,
    pub kind: Option<RefKind>,
    pub form: Option<RefForm>,
    pub qualifier: Option<&'a str>,
}

/// 判断 `usage` 是否可能指向 `def`（在同一图 `graph` 上核对语言家族、调用形态、crate 路径与可见性）。
pub fn ref_matches_def(
    pkgs: &PackageMap,
    graph: &Graph,
    def: &DefInfo<'_>,
    usage: &RefInfo<'_>,
) -> bool {
    let def_lang = Lang::from_path(def.path);
    let use_lang = Lang::from_path(usage.path);
    // 1. 两个文件都有已知语言时，语言家族必须一致（TS/TSX 归为一族）。
    if let (Some(dl), Some(ul)) = (def_lang, use_lang)
        && dl.family() != ul.family()
    {
        return false;
    }

    // 2. 区分方法调用、自由函数调用与类型关联调用。
    if usage.kind == Some(RefKind::Call)
        && !call_form_compatible(graph, def.kind, def.container, usage.form, usage.qualifier)
    {
        return false;
    }

    // 3. Rust 跨 crate 依赖边界、可见性与显式路径前缀。
    if def_lang == Some(Lang::Rust) && use_lang == Some(Lang::Rust) {
        return rust_paths_compatible(pkgs, graph, def, usage);
    }
    true
}

fn call_form_compatible(
    graph: &Graph,
    def_kind: DefKind,
    def_container: Option<&str>,
    form: Option<RefForm>,
    qualifier: Option<&str>,
) -> bool {
    match form {
        // 实例方法调用（如 `f.try_lock()`、`self.run()`、`this.run()`）只能指向 Method。
        Some(RefForm::Method) => def_kind == DefKind::Method,
        // 自由调用/模块路径调用（如 `try_lock()`、`slots::try_lock()`）不能指向 impl/class 方法。
        Some(RefForm::Free) => def_kind != DefKind::Method,
        // 类型关联调用（如 `File::try_lock()`、`Store::open()`）不指向自由函数/宏/模块；
        // 若已知目标类型名且不是 `Self`/类型别名，还需与 `impl`/`trait` 容器相容。
        Some(RefForm::Assoc) => {
            if matches!(def_kind, DefKind::Fn | DefKind::Macro | DefKind::Mod) {
                return false;
            }
            if let (Some(container), Some(ty)) =
                (def_container, qualifier.and_then(|q| q.rsplit("::").next()))
                && ty != "Self"
                && !ident_in_text(container, ty)
                && !has_type_alias(graph, ty)
            {
                return false;
            }
            true
        }
        // Python/TS 的 `obj.foo()` 既可能是方法也可能是模块函数；`None` 兼容旧数据或非图文件。
        Some(RefForm::Member) | None => true,
    }
}

fn rust_paths_compatible(
    pkgs: &PackageMap,
    graph: &Graph,
    def: &DefInfo<'_>,
    usage: &RefInfo<'_>,
) -> bool {
    let def_pkg = pkgs.package_of(def.path);
    let use_pkg = pkgs.package_of(usage.path);

    // 3a. 跨 Cargo 包：调用方必须能（直接或传递）依赖到定义方，且定义本身对外可见。
    if def_pkg != use_pkg {
        if !pkgs.pkg_reaches(&use_pkg, &def_pkg) {
            return false;
        }
        if !is_rust_cross_crate_visible(def.kind, def.signature, def.container) {
            return false;
        }
    }

    // 3b. 源码里能直接看出限定路径前缀时，按路径首段分清 crate。
    let Some(raw_qual) = usage.qualifier else {
        return true;
    };
    let qual = raw_qual.trim().trim_start_matches("::");
    let Some(first) = qual.split("::").next().filter(|s| !s.is_empty()) else {
        return true;
    };
    // 标准库前缀（std:: / core:: / alloc:: 等）不指向仓内定义。
    if RUST_STD_CRATES.contains(&first) && pkgs.crate_dir_for_ident(first).is_none() {
        return false;
    }
    // crate:: / self:: / super:: 只能指向调用方自己所在的包。
    if matches!(first, "crate" | "self" | "super") {
        return def_pkg == use_pkg;
    }
    // 首段是已知工作区 crate 名：定义必须在那个 crate（或其传递依赖的重导出）里，或同包同名模块里。
    if let Some(target_pkg) = pkgs.crate_dir_for_ident(first) {
        return def_pkg == target_pkg
            || pkgs.pkg_reaches(target_pkg, &def_pkg)
            || (def_pkg == use_pkg && has_module_in_pkg(pkgs, graph, &use_pkg, first));
    }
    // 首段是本包声明的外部第三方依赖 crate（且本包没有同名模块）：不指向仓内定义。
    !(pkgs.is_external_dep_ident(&use_pkg, first)
        && !has_module_in_pkg(pkgs, graph, &use_pkg, first))
}

/// Rust 定义是否可能被其他 crate 看到：
/// - `macro_rules!`（可能带 `#[macro_export]`）、`trait` 内方法和 `impl Trait for Type` 方法保守视为可见；
/// - 其余顶层定义与固有 `impl Type` 方法必须以非受限 `pub ` 开头（`pub(crate)`/`pub(super)`/私有均不可跨 crate）。
pub fn is_rust_cross_crate_visible(
    kind: DefKind,
    signature: &str,
    container: Option<&str>,
) -> bool {
    if kind == DefKind::Macro {
        return true;
    }
    if let Some(c) = container
        && (c.starts_with("trait ") || (c.starts_with("impl ") && c.contains(" for ")))
    {
        return true;
    }
    let sig = signature.trim_start();
    let Some(rest) = sig.strip_prefix("pub") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    first.is_ascii_whitespace() && !rest.trim_start().starts_with('(')
}

fn has_type_alias(graph: &Graph, name: &str) -> bool {
    graph.defs_of(name).iter().any(|d| d.kind == DefKind::Type)
}

fn has_module_in_pkg(pkgs: &PackageMap, graph: &Graph, pkg: &str, mod_name: &str) -> bool {
    let suffix_rs = format!("/{mod_name}.rs");
    let suffix_mod = format!("/{mod_name}/mod.rs");
    let root_rs = format!("{mod_name}.rs");
    if graph.files.keys().any(|p| {
        pkgs.package_of(p) == pkg
            && (p == &root_rs || p.ends_with(&suffix_rs) || p.ends_with(&suffix_mod))
    }) {
        return true;
    }
    graph
        .defs_of(mod_name)
        .iter()
        .any(|d| d.kind == DefKind::Mod && pkgs.package_of(&d.path) == pkg)
}

fn ident_in_text(text: &str, ident: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|tok| tok == ident)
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
    fn visibility_check_distinguishes_pub_from_private_and_pub_crate() {
        assert!(is_rust_cross_crate_visible(
            DefKind::Fn,
            "pub fn try_lock(p: &Path)",
            None
        ));
        assert!(is_rust_cross_crate_visible(
            DefKind::Fn,
            "pub async fn run()",
            None
        ));
        assert!(!is_rust_cross_crate_visible(
            DefKind::Fn,
            "fn try_lock(p: &Path)",
            None
        ));
        assert!(!is_rust_cross_crate_visible(
            DefKind::Fn,
            "pub(crate) fn try_lock(p: &Path)",
            None
        ));
        assert!(!is_rust_cross_crate_visible(
            DefKind::Fn,
            "pub(super) fn try_lock(p: &Path)",
            None
        ));
        assert!(is_rust_cross_crate_visible(
            DefKind::Method,
            "fn fmt(&self)",
            Some("impl Display for Foo")
        ));
        assert!(is_rust_cross_crate_visible(
            DefKind::Method,
            "fn exec(&self)",
            Some("trait Runner")
        ));
        assert!(!is_rust_cross_crate_visible(
            DefKind::Method,
            "fn inner(&self)",
            Some("impl Foo")
        ));
    }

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
