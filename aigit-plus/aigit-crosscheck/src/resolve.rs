//! 符号解析与消歧：按语言家族、调用形态、Rust 可见性范围（私有/模块子树、`pub(crate)`、`pub`）
//! 以及限定路径前缀 `A::B`（所属类型名或模块名）判断一处引用是否可能指向某个定义。

use aigit_graph::{DefKind, Graph, Lang, RefForm, RefKind};

pub use crate::pkgmap::PackageMap;

/// Rust 标准库内置 crate 名：只要工作区里没有同名包，带此前缀的限定路径一定不指向仓内定义。
const RUST_STD_CRATES: &[&str] = &["std", "core", "alloc", "proc_macro", "test"];

/// Rust 符号的可见性级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RustVis {
    /// 私有（无 `pub` 或 `pub(self)`）：仅定义所在模块（文件及子模块）可见。
    Private,
    /// `pub(super)`：定义所在模块的父模块及其子树可见。
    Super,
    /// `pub(crate)` 或 `pub(in ...)`：仅同一个包可见。
    Crate,
    /// 非受限 `pub`（或宏、`impl Trait for Type` 方法）：同包及依赖此包的包可见。
    Public,
}

/// 一处被删或被改签名的定义摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefInfo<'a> {
    pub name: &'a str,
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

/// 判断 `usage` 是否可能指向 `def`（在同一图 `graph` 上核对语言家族、调用形态、可见性与限定路径）。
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

    // 3. Rust 可见性范围（模块子树 / 同包 / 依赖包）与显式限定路径前缀。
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
        // 若已知目标类型名且不是 `Self`/类型别名，还需与 `impl`/`trait`/`enum` 容器相容。
        Some(RefForm::Assoc) => {
            if matches!(def_kind, DefKind::Fn | DefKind::Macro | DefKind::Mod) {
                return false;
            }
            if let (Some(container), Some(ty)) =
                (def_container, qualifier.and_then(|q| q.rsplit("::").next()))
                && !owner_type_matches(graph, container, ty)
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

    // 3a. 按可见性定范围：私有仅本模块及子模块，`pub(super)` 仅父模块子树，`pub(crate)` 仅同包，`pub` 含依赖包。
    let vis = rust_visibility(graph, def);
    let visible = match vis {
        RustVis::Private => def_pkg == use_pkg && in_module_or_submodule(def.path, usage.path),
        RustVis::Super => def_pkg == use_pkg && in_parent_module_or_submodule(def.path, usage.path),
        RustVis::Crate => def_pkg == use_pkg,
        RustVis::Public => def_pkg == use_pkg || pkgs.pkg_reaches(&use_pkg, &def_pkg),
    };
    if !visible {
        return false;
    }

    // 3b. 源码里写成限定路径 `A::B` 时，先核对首段 crate 边界，再核对末段 `A` 是否对上符号所属。
    let Some(raw_qual) = usage.qualifier else {
        return true;
    };
    let qual = raw_qual.trim().trim_start_matches("::");
    let Some(first) = qual.split("::").next().filter(|s| !s.is_empty()) else {
        return true;
    };
    if !first_segment_compatible(pkgs, graph, &def_pkg, &use_pkg, first) {
        return false;
    }
    qualifier_matches_owner(pkgs, graph, def, &def_pkg, qual)
}

fn first_segment_compatible(
    pkgs: &PackageMap,
    graph: &Graph,
    def_pkg: &str,
    use_pkg: &str,
    first: &str,
) -> bool {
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
            || pkgs.pkg_reaches(target_pkg, def_pkg)
            || (def_pkg == use_pkg && has_module_in_pkg(pkgs, graph, use_pkg, first));
    }
    // 首段是本包声明的外部第三方依赖 crate（且本包没有同名模块）：不指向仓内定义。
    !(pkgs.is_external_dep_ident(use_pkg, first) && !has_module_in_pkg(pkgs, graph, use_pkg, first))
}

/// 核对限定路径 `...::A::B` 的末段前缀 `A` 是否能对上符号 `def` 的所属（类型名或模块名）。
fn qualifier_matches_owner(
    pkgs: &PackageMap,
    graph: &Graph,
    def: &DefInfo<'_>,
    def_pkg: &str,
    qual: &str,
) -> bool {
    let Some(last) = qual.rsplit("::").next().filter(|s| !s.is_empty()) else {
        return true;
    };
    let leaf_container = def.container.and_then(|c| c.rsplit("::").next());
    let type_container = leaf_container
        .filter(|c| c.starts_with("impl ") || c.starts_with("trait ") || c.starts_with("enum "));

    if last == "Self" {
        return type_container.is_some();
    }
    if matches!(last, "crate" | "self" | "super") {
        return def.kind != DefKind::Method;
    }
    if let Some(container) = type_container {
        return owner_type_matches(graph, container, last);
    }

    // 模块级符号：`A` 必须对上所在内联模块、所在文件模块、所属包（或重导出包）名，或重导出它的祖先模块。
    if let Some(mod_seg) = leaf_container.and_then(|c| c.strip_prefix("mod "))
        && mod_seg.trim() == last
    {
        return true;
    }
    if module_name_of(def.path) == Some(last) {
        return true;
    }
    if pkgs.crate_ident_of(def_pkg) == Some(last) {
        return true;
    }
    if let Some(target_pkg) = pkgs.crate_dir_for_ident(last)
        && (target_pkg == def_pkg || pkgs.pkg_reaches(target_pkg, def_pkg))
    {
        return true;
    }
    ancestor_reexports(graph, def, last)
}

fn owner_type_matches(graph: &Graph, container: &str, ty: &str) -> bool {
    let seg = container.rsplit("::").next().unwrap_or(container);
    if ty == "Self" || ident_in_text(seg, ty) || has_type_alias(graph, ty) {
        return true;
    }
    if let Some(tr) = seg.strip_prefix("trait ").map(str::trim)
        && has_trait_impl_for(graph, tr, ty)
    {
        return true;
    }
    false
}

/// 检查 `def` 的祖先模块文件（如 `src/workdir/mod.rs`、`src/workdir.rs`，或含内联 `mod` 的本文件）
/// 是否存在对 `def.name` 或子模块名的 `Import`（对应 `pub use sub::item` / `pub use sub::*`）。
fn ancestor_reexports(graph: &Graph, def: &DefInfo<'_>, mod_name: &str) -> bool {
    let mut child_mod = module_name_of(def.path).map(str::to_string);
    if let Some(inline) = def
        .container
        .and_then(|c| c.rsplit("::").next())
        .and_then(|c| c.strip_prefix("mod "))
        .map(str::trim)
    {
        if module_name_of(def.path) == Some(mod_name)
            && file_imports_any(graph, def.path, def.name, Some(inline))
        {
            return true;
        }
        child_mod = Some(inline.to_string());
    }
    let mut dir = parent_dir(def.path);
    if def.path.ends_with("/mod.rs") || def.path == "mod.rs" {
        dir = parent_dir(dir);
    }
    while !dir.is_empty() {
        let name = dir.rsplit('/').next().unwrap_or(dir);
        if name == "src" {
            break;
        }
        if name == mod_name {
            let mod_rs = format!("{dir}/mod.rs");
            let file_rs = format!("{dir}.rs");
            return file_imports_any(graph, &mod_rs, def.name, child_mod.as_deref())
                || file_imports_any(graph, &file_rs, def.name, child_mod.as_deref());
        }
        child_mod = Some(name.to_string());
        dir = parent_dir(dir);
    }
    false
}

fn file_imports_any(graph: &Graph, path: &str, sym: &str, child_mod: Option<&str>) -> bool {
    let Some(fg) = graph.file(path).filter(|f| f.is_ok()) else {
        return false;
    };
    fg.refs.iter().any(|r| {
        r.kind == RefKind::Import && (r.name == sym || child_mod.is_some_and(|m| r.name == m))
    })
}

/// 推算 Rust 定义的可见性：
/// - `macro_rules!` 与 `impl Trait for Type` 方法保守视为 `Public`；
/// - 枚举变体继承同文件所属 `enum` 的可见性，`trait` 内方法继承同文件所属 `trait` 的可见性；
/// - 其余按定义签名开头的 `pub` / `pub(crate)` / `pub(super)` / `pub(self)` 判断。
pub fn rust_visibility(graph: &Graph, def: &DefInfo<'_>) -> RustVis {
    if def.kind == DefKind::Macro {
        return RustVis::Public;
    }
    let leaf = def.container.and_then(|c| c.rsplit("::").next());
    if let Some(c) = leaf {
        if c.starts_with("impl ") && c.contains(" for ") {
            return RustVis::Public;
        }
        if let Some(tr) = c.strip_prefix("trait ").map(str::trim) {
            return container_def_visibility(graph, def.path, DefKind::Trait, tr)
                .unwrap_or(RustVis::Public);
        }
        if def.kind == DefKind::Variant
            && let Some(en) = c.strip_prefix("enum ").map(str::trim)
        {
            return container_def_visibility(graph, def.path, DefKind::Enum, en)
                .unwrap_or_else(|| parse_rust_visibility(def.signature));
        }
    }
    parse_rust_visibility(def.signature)
}

fn container_def_visibility(
    graph: &Graph,
    path: &str,
    kind: DefKind,
    name: &str,
) -> Option<RustVis> {
    let fg = graph.file(path).filter(|f| f.is_ok())?;
    let def = fg.defs.iter().find(|d| d.kind == kind && d.name == name)?;
    Some(parse_rust_visibility(&def.signature))
}

/// 从 Rust 定义签名开头解析可见性。
pub fn parse_rust_visibility(signature: &str) -> RustVis {
    let sig = signature.trim_start();
    let Some(rest) = sig.strip_prefix("pub") else {
        return RustVis::Private;
    };
    let Some(first) = rest.chars().next() else {
        return RustVis::Private;
    };
    if first == '(' || first.is_ascii_whitespace() {
        let trimmed = rest.trim_start();
        if let Some(after_open) = trimmed.strip_prefix('(')
            && let Some(end) = after_open.find(')')
        {
            let scope = after_open[..end].trim();
            return match scope {
                "self" => RustVis::Private,
                "super" => RustVis::Super,
                _ => RustVis::Crate,
            };
        }
        if first.is_ascii_whitespace() {
            return RustVis::Public;
        }
    }
    RustVis::Private
}

/// Rust 定义是否可能被其他 crate 看到（`Public`）。
pub fn is_rust_cross_crate_visible(
    kind: DefKind,
    signature: &str,
    container: Option<&str>,
) -> bool {
    let info = DefInfo {
        name: "",
        path: "",
        kind,
        signature,
        container,
    };
    rust_visibility(&Graph::empty(""), &info) == RustVis::Public
}

/// 判断 `use_path` 是否就在 `def_path` 所在模块或它的子模块里。
pub fn in_module_or_submodule(def_path: &str, use_path: &str) -> bool {
    if def_path == use_path {
        return true;
    }
    if let Some(src_dir) = crate_root_src_dir(def_path) {
        let under_src = if src_dir.is_empty() {
            true
        } else {
            use_path.starts_with(&format!("{src_dir}/"))
        };
        if !under_src {
            return false;
        }
        let rel = if src_dir.is_empty() {
            use_path
        } else {
            &use_path[src_dir.len() + 1..]
        };
        let other_root = if def_path.ends_with("lib.rs") {
            "main.rs"
        } else {
            "lib.rs"
        };
        return rel != other_root && !rel.starts_with("bin/");
    }
    let Some(prefix) = module_subtree_dir(def_path) else {
        return false;
    };
    use_path.starts_with(&format!("{prefix}/"))
}

/// 判断 `use_path` 是否在 `def_path` 的父模块或其子树里（供 `pub(super)` 使用）。
pub fn in_parent_module_or_submodule(def_path: &str, use_path: &str) -> bool {
    if in_module_or_submodule(def_path, use_path) {
        return true;
    }
    if crate_root_src_dir(def_path).is_some() {
        return false;
    }
    let mut dir = parent_dir(def_path);
    if def_path.ends_with("/mod.rs") || def_path == "mod.rs" {
        dir = parent_dir(dir);
    }
    if dir.is_empty() {
        return false;
    }
    if dir == "src" || dir.ends_with("/src") {
        let prefix = format!("{dir}/");
        return use_path.starts_with(&prefix) && !use_path[prefix.len()..].starts_with("bin/");
    }
    use_path == format!("{dir}.rs") || use_path.starts_with(&format!("{dir}/"))
}

fn crate_root_src_dir(path: &str) -> Option<&str> {
    if let Some(dir) = path
        .strip_suffix("/src/lib.rs")
        .or_else(|| path.strip_suffix("/src/main.rs"))
    {
        return Some(if dir.is_empty() {
            "src"
        } else {
            &path[..dir.len() + 4]
        });
    }
    if path == "src/lib.rs" || path == "src/main.rs" {
        return Some("src");
    }
    None
}

fn module_subtree_dir(path: &str) -> Option<&str> {
    if let Some(dir) = path.strip_suffix("/mod.rs") {
        return (!dir.is_empty()).then_some(dir);
    }
    path.strip_suffix(".rs").filter(|s| !s.is_empty())
}

/// Rust 文件对应的模块名（`lib.rs`/`main.rs` 是 crate 根，返回 `None`）。
pub fn module_name_of(path: &str) -> Option<&str> {
    if crate_root_src_dir(path).is_some() || path == "lib.rs" || path == "main.rs" {
        return None;
    }
    if let Some(dir) = path.strip_suffix("/mod.rs") {
        return dir.rsplit('/').next().filter(|s| !s.is_empty());
    }
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(".rs")
        .filter(|s| !s.is_empty() && *s != "mod")
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn has_type_alias(graph: &Graph, name: &str) -> bool {
    graph.defs_of(name).iter().any(|d| d.kind == DefKind::Type)
}

fn has_trait_impl_for(graph: &Graph, trait_name: &str, ty: &str) -> bool {
    graph.files.values().any(|fg| {
        fg.is_ok()
            && fg.defs.iter().any(|d| {
                d.container.as_deref().is_some_and(|c| {
                    let seg = c.rsplit("::").next().unwrap_or(c);
                    seg.starts_with("impl ")
                        && seg.split_once(" for ").is_some_and(|(lhs, rhs)| {
                            ident_in_text(lhs, trait_name) && ident_in_text(rhs, ty)
                        })
                })
            })
    })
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

        assert_eq!(parse_rust_visibility("fn f()"), RustVis::Private);
        assert_eq!(parse_rust_visibility("pub(self) fn f()"), RustVis::Private);
        assert_eq!(parse_rust_visibility("pub(super) fn f()"), RustVis::Super);
        assert_eq!(parse_rust_visibility("pub(crate) fn f()"), RustVis::Crate);
        assert_eq!(
            parse_rust_visibility("pub(in crate::foo) fn f()"),
            RustVis::Crate
        );
        assert_eq!(parse_rust_visibility("pub fn f()"), RustVis::Public);
    }

    #[test]
    fn module_and_parent_containment_follows_rust_layout() {
        assert!(in_module_or_submodule("src/a.rs", "src/a.rs"));
        assert!(in_module_or_submodule("src/a.rs", "src/a/sub.rs"));
        assert!(!in_module_or_submodule("src/a.rs", "src/b.rs"));
        assert!(!in_module_or_submodule("src/a.rs", "src/a_extra.rs"));

        assert!(in_module_or_submodule("src/a/mod.rs", "src/a/sub.rs"));
        assert!(!in_module_or_submodule("src/a/mod.rs", "src/b.rs"));

        assert!(in_module_or_submodule(
            "crates/x/src/lib.rs",
            "crates/x/src/sub.rs"
        ));
        assert!(!in_module_or_submodule(
            "crates/x/src/lib.rs",
            "crates/x/src/main.rs"
        ));
        assert!(!in_module_or_submodule(
            "crates/x/src/lib.rs",
            "crates/x/tests/it.rs"
        ));

        assert!(in_parent_module_or_submodule(
            "src/core/hook.rs",
            "src/core/agents.rs"
        ));
        assert!(in_parent_module_or_submodule(
            "src/core/hook.rs",
            "src/core.rs"
        ));
        assert!(!in_parent_module_or_submodule(
            "src/core/hook.rs",
            "src/other/x.rs"
        ));
    }
}
