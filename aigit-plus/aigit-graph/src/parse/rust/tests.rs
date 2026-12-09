//! Rust 枚举变体、模式限定路径与宏 token 树解析测试。

use crate::model::{DefKind, FileStatus, Lang, RefForm, RefKind};
use crate::parse::parse_bytes;

#[test]
fn rust_enum_variants_are_defs_and_patterns_keep_qualifiers() {
    let code = r#"
enum Carry {
    Brought,
    Skipped(i32),
}

fn check(c: Carry) -> i32 {
    match c {
        Carry::Skipped(sig) => sig,
        Carry::Brought => 0,
    }
}
"#;
    let a = parse_bytes(Lang::Rust, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);

    let skipped_def = a
        .defs
        .iter()
        .find(|d| d.name == "Skipped")
        .expect("Skipped variant def");
    assert_eq!(skipped_def.kind, DefKind::Variant);
    assert_eq!(skipped_def.container.as_deref(), Some("enum Carry"));
    assert_eq!(skipped_def.signature, "Skipped(i32)");

    // Variant definitions must not be emitted as unqualified refs on the definition line.
    assert!(
        !a.refs
            .iter()
            .any(|r| r.name == "Skipped" && r.lines.contains(&skipped_def.line)),
        "variant def line should not be recorded as ref: {:?}",
        a.refs
    );

    // Match pattern `Carry::Skipped(sig)` keeps qualifier `Carry`.
    assert!(
        a.refs.iter().any(|r| {
            r.name == "Skipped"
                && r.kind == RefKind::Type
                && r.qualifier.as_deref() == Some("Carry")
        }),
        "missing qualified pattern ref: {:?}",
        a.refs
    );
}

#[test]
fn rust_macro_token_tree_skips_fields_and_tags_methods_and_paths() {
    let code = r#"
fn test_macro() {
    assert!(!s.session.seen[MAIN].contains_key("Cargo.toml"));
    assert_eq!(val, ChildOutcome::Skipped);
    assert!(Foo::build(1) > 0);
}
"#;
    let a = parse_bytes(Lang::Rust, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);

    assert!(
        !a.refs.iter().any(|r| r.name == "seen"),
        "field access s.session.seen inside macro must not become a symbol ref: {:?}",
        a.refs
    );
    assert!(
        a.refs.iter().any(|r| {
            r.name == "contains_key" && r.kind == RefKind::Call && r.form == Some(RefForm::Method)
        }),
        "method call inside macro should be RefForm::Method: {:?}",
        a.refs
    );
    assert!(
        a.refs
            .iter()
            .any(|r| { r.name == "Skipped" && r.qualifier.as_deref() == Some("ChildOutcome") }),
        "path inside macro should retain qualifier: {:?}",
        a.refs
    );
    assert!(
        a.refs.iter().any(|r| {
            r.name == "build"
                && r.kind == RefKind::Call
                && r.form == Some(RefForm::Assoc)
                && r.qualifier.as_deref() == Some("Foo")
        }),
        "assoc call inside macro should retain form and qualifier: {:?}",
        a.refs
    );
}

#[test]
fn rust_struct_fields_and_patterns_are_skipped_inside_and_outside_macros() {
    let code = r#"
struct TurnPlan {
    land: bool,
    holds: u32,
}

fn demo(p: TurnPlan) -> bool {
    let direct = TurnPlan { land: true, holds: make_holds() };
    let short = TurnPlan { land, holds: 1 };
    let TurnPlan { land: flag, holds } = direct;
    let TurnPlan { ref land, .. } = short;
    assert_eq!(p, TurnPlan { land: true, holds: 0 });
    assert_eq!(p, TurnPlan { land, holds: 0 });
    assert_eq!(p, TurnPlan { land });
    assert!(matches!(p, TurnPlan { land: true, .. }));
    assert!(matches!(p, TurnPlan { land, .. }));
    let _ = (flag, holds, land);
    p.land
}
fn demo_macros_without_local_binding(p: TurnPlan) {
    assert_eq!(p, TurnPlan { land: true, holds: DEFAULT_HOLDS });
    assert_eq!(p, TurnPlan { land, holds: 0 });
    assert_eq!(p, TurnPlan { holds: 0, land });
    assert_eq!(p, TurnPlan { land });
    assert!(matches!(p, TurnPlan { land: true, .. }));
    assert!(matches!(p, TurnPlan { land, .. }));
    assert!(matches!(p, TurnPlan { ref land }));
}

macro_rules! const_body {
    () => {
        MACRO_BODY_CONST
    };
}
"#;
    let a = parse_bytes(Lang::Rust, code.as_bytes());
    assert_eq!(a.status, FileStatus::Ok);
    assert!(
        !a.refs.iter().any(|r| r.name == "land"),
        "struct fields/patterns/field-access must not become symbol refs: {:?}",
        a.refs
    );
    assert!(
        !a.refs.iter().any(|r| r.name == "holds"),
        "holds field must not become symbol ref: {:?}",
        a.refs
    );
    assert!(
        a.refs
            .iter()
            .any(|r| r.name == "make_holds" && r.kind == RefKind::Call),
        "field value expression must still be walked: {:?}",
        a.refs
    );
    assert!(
        a.refs
            .iter()
            .any(|r| r.name == "DEFAULT_HOLDS" && r.kind == RefKind::Value),
        "field value const inside macro must still be extracted: {:?}",
        a.refs
    );
    assert!(
        a.refs
            .iter()
            .any(|r| r.name == "MACRO_BODY_CONST" && r.kind == RefKind::Value),
        "single-ident macro body block must not be mistaken for struct literal: {:?}",
        a.refs
    );
}
