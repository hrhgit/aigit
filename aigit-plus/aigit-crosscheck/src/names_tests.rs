use super::*;

#[test]
fn names_skip_short_and_digits() {
    let v: Vec<&str> = names_in("let id = old_helper(x, 42) + Foo2;").collect();
    assert_eq!(v, vec!["let", "old_helper", "Foo2"]);
}

#[test]
fn within_classifies_code_comments_and_strings() {
    assert_eq!(within("    old_helper();", "old_helper"), "code");
    assert_eq!(within("    // call old_helper()", "old_helper"), "comment");
    assert_eq!(within("x(); // old_helper", "old_helper"), "comment");
    assert_eq!(within("# old_helper", "old_helper"), "comment");
    assert_eq!(within("x = 1 # old_helper", "old_helper"), "comment");
    assert_eq!(within("#说明 old_helper", "old_helper"), "comment");

    // `#` 后紧跟 ASCII 字母、`[`、`!` 不当成注释。
    assert_eq!(within("#[derive(old_helper)]", "old_helper"), "code");
    assert_eq!(within("#![allow(old_helper)]", "old_helper"), "code");
    assert_eq!(within("#define FOO old_helper", "old_helper"), "code");
    assert_eq!(within(r#"#include "old_helper.h""#, "old_helper"), "string");

    // `--` 后跟空白才算注释，自减不算。
    assert_eq!(within("-- old_helper", "old_helper"), "comment");
    assert_eq!(within("SELECT 1 --\told_helper", "old_helper"), "comment");
    assert_eq!(within("--old_helper;", "old_helper"), "code");

    // 块注释、HTML 注释及块注释中间行。
    assert_eq!(within("/* old_helper */", "old_helper"), "comment");
    assert_eq!(within("/* note */ old_helper()", "old_helper"), "code");
    assert_eq!(within("<!-- old_helper -->", "old_helper"), "comment");
    assert_eq!(within("<!-- note --> old_helper", "old_helper"), "code");
    assert_eq!(within(" * old_helper", "old_helper"), "comment");
    assert_eq!(within("* old_helper", "old_helper"), "comment");

    // 字符串与转义。
    assert_eq!(within(r#"let s = "old_helper";"#, "old_helper"), "string");
    assert_eq!(
        within(r#"let s = "say \"old_helper\"";"#, "old_helper"),
        "string"
    );
    assert_eq!(
        within(r#"let s = "escaped \\"; old_helper();"#, "old_helper"),
        "code"
    );
    assert_eq!(within("let s = 'old_helper';", "old_helper"), "string");
    assert_eq!(
        within(r"let s = 'it\'s old_helper';", "old_helper"),
        "string"
    );
    assert_eq!(within("let s = `old_helper`;", "old_helper"), "string");

    // 字符串里的注释符号不算注释；注释里的引号不算字符串。
    assert_eq!(
        within(r#"let u = "http://old_helper";"#, "old_helper"),
        "string"
    );
    assert_eq!(
        within(r#"let s = "a // b"; old_helper();"#, "old_helper"),
        "code"
    );
    assert_eq!(
        within(r#"let s = "a # b"; old_helper();"#, "old_helper"),
        "code"
    );
    assert_eq!(within(r#"// "old_helper""#, "old_helper"), "comment");
    assert_eq!(within(r#"/* "old_helper" */"#, "old_helper"), "comment");

    // 只看第一次出现的完整标识符。
    assert_eq!(
        within(r#"let old_helper_v2 = "old_helper";"#, "old_helper"),
        "string"
    );
    assert_eq!(within("old_helper(); // old_helper", "old_helper"), "code");
    assert_eq!(
        within(r#"let s = "old_helper"; old_helper();"#, "old_helper"),
        "string"
    );
}

#[test]
fn uses_classifies_unclipped_long_line() {
    let padding = "x".repeat(180);
    let line = format!("let _ = \"{padding}\"; // old_helper");
    // 按文本切的名字判断位置时看的是整行，不是截短后的。
    let pos = line.find("old_helper").unwrap();
    assert_eq!(within_at(&line, pos), "comment");
    assert!(clip(&line).len() < line.len());
}
