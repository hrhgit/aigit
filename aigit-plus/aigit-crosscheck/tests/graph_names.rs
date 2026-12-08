//! 名字交叉检查改用依赖图（`docs/plus/crosscheck.md` 的“名字怎么切”、`graph.md` 要测的第 3 条）：
//! 图知道的文件里注释、字符串里碰巧同名的不算；图说“不知道”的文件照旧按文本查。

mod common;
use common::Lab;

/// a 删掉 `old_helper`。
fn deleter(lab: &Lab) -> String {
    let a = lab.connect("a");
    lab.write(&a, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&a)
}

#[test]
fn comments_and_strings_in_known_files_are_not_uses() {
    let lab = Lab::new("graph-text");
    deleter(&lab);
    let b = lab.connect("b");
    // 上一波碰到的误报：字符串里的 `"fn_0"` 样的名字、注释里的普通单词。
    lab.write(
        &b,
        "src/extra.rs",
        "// old_helper used to live here\nfn extra() -> &'static str {\n    \"old_helper\"\n}\n",
    );
    lab.write(
        &b,
        "py/tool.py",
        "# old_helper is gone\ndef tool():\n    return 'old_helper'\n",
    );
    lab.publish(&b);
    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
}

#[test]
fn name_left_only_in_a_comment_is_gone() {
    let lab = Lab::new("graph-gone");
    let a = lab.connect("a");
    // 删掉定义，只在注释里留了它的名字：图看来代码里已经没有了。
    lab.write(
        &a,
        "src/lib.rs",
        "// old_helper was removed, use keep_me\npub fn keep_me() {}\n",
    );
    let ca = lab.publish(&a);
    let b = lab.connect("b");
    lab.write(&b, "src/extra.rs", "fn extra() {\n    old_helper();\n}\n");
    let cb = lab.publish(&b);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["kind"], "name");
    assert_eq!(hits[0]["change"], cb.as_str());
    assert_eq!(hits[0]["other"], ca.as_str());
    assert_eq!(hits[0]["within"], "code");
}

#[test]
fn unknown_files_fall_back_to_text() {
    let lab = Lab::new("graph-unknown");
    let ca = deleter(&lab);
    let b = lab.connect("b");
    // 不支持的语言、和解析不了的 Rust 文件：按文本查，注释里的也算。
    lab.write(&b, "tools/x.go", "// old_helper\nfunc x() {}\n");
    lab.write(&b, "src/broken.rs", "fn broken( {{{ old_helper ))) <<<\n");
    let cb = lab.publish(&b);
    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "一个名字一条：{hits:?}");
    let h = &hits[0];
    assert_eq!(h["change"], cb.as_str());
    assert_eq!(h["other"], ca.as_str());
    let file = h["at"]["file"].as_str().unwrap();
    assert!(
        file == "tools/x.go" || file == "src/broken.rs",
        "挂在图不知道的文件上：{h}"
    );
}
