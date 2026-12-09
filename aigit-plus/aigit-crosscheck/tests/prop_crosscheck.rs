//! `aigit-crosscheck` 名字上下文分类（B20 纯计算）、删名字跟上主干之后照报（B20 端到端）、
//! 唯一编号不和自己的落地重号（B21）的属性测试。
//!
//! 依赖的公开纯计算函数：`aigit_crosscheck::names::{names_in, uses, within}`、`aigit_crosscheck::diff::FileDiff`，
//! 和一张空的依赖图（`aigit_graph::Graph::empty`：图不知道的文件按文本切名字）。

mod common;

use aigit_crosscheck::diff::FileDiff;
use aigit_crosscheck::names::{names_in, uses, within};
use aigit_graph::Graph;
use common::Lab;
use proptest::prelude::*;
use std::collections::BTreeSet;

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

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B20（端到端，docs/plus/crosscheck.md“名字交叉检查”；来源：4c72642、c7c2577）：
    // 删名字的一方落地后，用的一方就算跟上了主干（基线里已经没有这个名字），还按它开始时的
    // 基线照报；它自己新起的名字不报。
    #[test]
    fn b20_deleted_name_detected_even_after_sync_never_false_positive_on_new_name(
        del_name in ident(),
        fresh_name in ident(),
        user_syncs_first in any::<bool>(),
    ) {
        prop_assume!(del_name != fresh_name);
        let lab = Lab::new("prop-cc-names");
        let repo = lab.repo();
        lab.write(
            &repo,
            "src/lib.rs",
            &format!("pub fn {del_name}() {{}}\npub fn keep_me() {{}}\n"),
        );
        lab.git(&repo, &["add", "-A"]);
        lab.git(&repo, &["commit", "-q", "-m", "add target"]);
        // 这条命令把 main 分支上的提交收进主干。
        lab.aigit(&repo, &["status"]);

        let wa = lab.connect("wa");
        let wb = lab.connect("wb");
        // a 先记一版，开始时的基线定在删名字之前的主干上；b 删掉 del_name 并落地。
        lab.write(&wa, "src/use_a.rs", "pub fn seed() {}\n");
        let ca = lab.publish(&wa);
        lab.write(&wb, "src/lib.rs", "pub fn keep_me() {}\n");
        let cb = lab.publish(&wb);
        lab.land(&wb);
        if user_syncs_first {
            lab.aigit(&wa, &["sync"]);
        }

        // a 新写一行，同时用被删掉的 del_name 和自己新起的 fresh_name。
        lab.write(
            &wa,
            "src/use_a.rs",
            &format!("pub fn seed() {{\n    {del_name}();\n    {fresh_name}();\n}}\n"),
        );
        prop_assert_eq!(lab.publish(&wa), ca.clone());
        lab.check();

        let active = lab.active();
        let hit = |name: &str| {
            active.iter().find(|h| {
                h["kind"] == "name" && h["change"] == ca.as_str() && h["key"] == name
            })
        };
        let del = hit(&del_name);
        prop_assert!(
            del.is_some(),
            "deleted name {del_name} must be detected (sync={user_syncs_first}): {active:?}"
        );
        let del = del.unwrap();
        prop_assert_eq!(&del["other"], &serde_json::json!(cb));
        prop_assert_eq!(&del["other_landed"], &serde_json::json!(true));
        prop_assert!(
            hit(&fresh_name).is_none(),
            "newly invented name {fresh_name} must not trigger hit: {active:?}"
        );
    }

    // B21（docs/plus/crosscheck.md“唯一编号”与“自己早先落地的版本不算另一方”；来源：c7c2577）：
    // 一个改动落了一次还开着、接着改，不和自己落到主干上的编号重（按行、按路径两种规则都一样）；
    // 另一个改动真加了同一个号，报给后加的那一方。
    #[test]
    fn b21_unique_never_self_collides_or_same_path_collides(
        code_num in 300u32..900,
        mig_num in 10u32..99,
        other_also_adds in any::<bool>(),
    ) {
        let lab = Lab::new("prop-cc-uniq");
        let repo = lab.repo();
        lab.git(&repo, &["config", "aigit-crosscheck.unique.err.paths", "errors*.txt"]);
        lab.git(&repo, &["config", "aigit-crosscheck.unique.err.pattern", r"E(\d{3})"]);
        lab.git(&repo, &["config", "aigit-crosscheck.unique.mig.paths", "migrations/*.sql"]);
        lab.git(&repo, &["config", "aigit-crosscheck.unique.mig.pattern", r"^migrations/(\d{4})_"]);
        lab.git(&repo, &["config", "aigit-crosscheck.unique.mig.in", "path"]);

        let wa = lab.connect("wa");
        let wb = lab.connect("wb");
        let code = format!("{code_num}");
        let mig = format!("00{mig_num}");

        // a 加一个错误码和一个迁移，落一次地，改动还开着。
        lab.write(&wa, "errors_a.txt", &format!("E{code} mine\n"));
        lab.write(&wa, &format!("migrations/{mig}_alpha.sql"), "select 1;\n");
        let ca = lab.publish(&wa);
        lab.land_keep_open(&wa);

        // a 接着改别的文件、又记一版：不和自己刚落到主干上的号重。
        lab.write(&wa, "src/extra.rs", "pub fn more() {}\n");
        prop_assert_eq!(lab.publish(&wa), ca.clone());
        lab.check();
        let self_hits: Vec<_> = lab
            .active()
            .into_iter()
            .filter(|h| h["kind"] == "unique" && h["change"] == ca.as_str())
            .collect();
        prop_assert!(
            self_hits.is_empty(),
            "change {ca} must not self-collide with its own landing: {self_hits:?}"
        );

        if other_also_adds {
            // b 用别的文件名加同一个迁移号、同一个错误码：两条规则都报给 b。
            lab.write(&wb, &format!("migrations/{mig}_beta.sql"), "select 2;\n");
            lab.write(&wb, "errors_b.txt", &format!("E{code} hers\n"));
            let cb = lab.publish(&wb);
            lab.check();
            let active = lab.active();
            let b_rules: BTreeSet<String> = active
                .iter()
                .filter(|h| h["kind"] == "unique" && h["change"] == cb.as_str())
                .filter_map(|h| h["rule"].as_str().map(str::to_string))
                .collect();
            prop_assert!(
                b_rules.contains("mig") && b_rules.contains("err"),
                "expected both mig and err unique hits for B, got: {active:?}"
            );
            prop_assert!(
                active.iter().all(|h| h["change"] != ca.as_str()),
                "the earlier one is not told: {active:?}"
            );
        }
    }
}
