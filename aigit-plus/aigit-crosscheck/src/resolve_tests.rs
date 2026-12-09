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
    assert!(in_module_or_submodule("src/mail.rs", "src/mail/mod.rs"));
    assert!(in_module_or_submodule("src/mail/mod.rs", "src/mail.rs"));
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

#[test]
fn lang_key_pairs_same_language_and_isolates_markdown_from_code() {
    assert!(same_language("src/a.rs", "src/b.rs"));
    assert!(same_language("web/a.ts", "web/b.tsx"));
    assert!(same_language("web/a.ts", "web/b.js"));
    assert!(same_language("pkg/a.py", "pkg/b.pyi"));
    assert!(same_language("docs/a.md", "docs/b.markdown"));
    assert!(same_language("src/a.c", "include/a.h"));
    assert!(same_language("scripts/a.sh", "scripts/b.bash"));
    assert!(!same_language("docs/dsh.md", "src/link.rs"));
    assert!(!same_language("src/lib.rs", "docs/guide.md"));
    assert!(!same_language("src/lib.rs", "src/lib.c"));
    assert!(!same_language("src/lib.rs", "pkg/a.py"));
    assert!(!same_language("src/lib.c", "scripts/a.sh"));
}
