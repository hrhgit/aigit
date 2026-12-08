//! 符号解析与消歧：区分方法调用与自由函数、按语言家族/Rust crate 路径/Cargo 依赖边界和可见性
//! 判断一处引用是否可能指向某个定义，避免跨 crate 与标准库方法同名误报（如 `std::fs::File::try_lock()`
//! 撞上另一 crate 里自定义函数 `try_lock`）。

use aigit_graph::{DefKind, Graph, Lang, RefForm, RefKind};

pub use crate::pkgmap::PackageMap;

/// Rust 标准库内置 crate 名：只要工作区里没有同名包，带此前缀的限定路径一定不指向仓内定义。
const RUST_STD_CRATES: &[&str] = &["std", "core", "alloc", "proc_macro", "test"];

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
}
