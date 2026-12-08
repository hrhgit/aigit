//! `aigit-crosscheck` 名字上下文分类属性测试（B20）。
//!
//! 依赖的公开纯计算函数：`aigit_crosscheck::names::{names_in, uses, within}`、`aigit_crosscheck::diff::FileDiff`，
//! 和一张空的依赖图（`aigit_graph::Graph::empty`：图不知道的文件按文本切名字）。

mod common;

use aigit_crosscheck::diff::FileDiff;
use aigit_crosscheck::names::{names_in, uses, within};
use aigit_graph::Graph;
use proptest::prelude::*;

fn ident() -> impl Strategy<Value = String> {
    "[a-z]{3,6}_[a-z0-9]{2,5}"
}

proptest! {
    #![proptest_config(common::proptest_config(64, 256))]

    // B20（纯计算部分）：`names::within` 与 `names::uses` 的上下文分类。
    // 不变量：
    // 1. 合法标识符在普通代码里是 `code`，在双引号/单引号/反引号字符串（含转义和内嵌注释符）里是 `string`，
    //    在 `//`、`# `、`-- `、`/* ... */`、`<!-- ... -->` 注释（含内嵌引号）里是 `comment`；
    // 2. `#` 紧跟字母/`[`/`!`（如 `#[...]`、`#define`）不视为注释；
    // 3. 超过 160 字符的长行在 `uses` 里按未截断原文分类，不退化。
    #[test]
    fn b20_within_classifies_code_comment_string_regardless_of_line_length(
        target in ident(),
        pad_len in 0usize..200,
        quote_style in 0u8..3,
        comment_style in 0u8..5,
    ) {
        let pad = "a".repeat(pad_len);
        // 1. 代码
        let code_line = format!("let _{pad} = {target}();");
        prop_assert_eq!(within(&code_line, &target), "code");
        prop_assert!(names_in(&code_line).any(|n| n == target));

        // 2. 字符串（含内嵌 //、#、转义引号）
        let (q, esc) = match quote_style {
            0 => ("\"", "\\\""),
            1 => ("'", "\\'"),
            _ => ("`", "\\`"),
        };
        let str_line = format!("let x = {q}{pad} // # {esc} {target}{q};");
        prop_assert_eq!(within(&str_line, &target), "string");

        // 3. 注释（含内嵌引号）
        let comment_line = match comment_style {
            0 => format!("let _ = \"{pad}\"; // \" {target}"),
            1 => format!("let _ = \"{pad}\"; # \" {target}"),
            2 => format!("SELECT '{pad}' -- ' {target}"),
            3 => format!("/* \"{pad}\" {target} */ let y = 1;"),
            _ => format!("<!-- \"{pad}\" {target} -->"),
        };
        prop_assert_eq!(within(&comment_line, &target), "comment");

        // 4. 长行经 uses 仍保持正确分类（图里没有这个文件，按文本切）。
        let files = vec![FileDiff {
            path: "src/gen.rs".into(),
            added: vec![(1, comment_line)],
            ..Default::default()
        }];
        let u = uses(&Graph::empty("0"), &files);
        prop_assert_eq!(u[&target].within, "comment");

        // 5. `#` 后紧跟 `[` 或字母是属性/预处理，不是注释；`--name` 不是 SQL 注释。
        let attr_line = format!("#[derive({target})]");
        prop_assert_eq!(within(&attr_line, &target), "code");
        let dec_line = format!("--{target};");
        prop_assert_eq!(within(&dec_line, &target), "code");
    }
}
