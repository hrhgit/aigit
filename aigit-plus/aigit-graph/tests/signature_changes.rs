//! 对应 `docs/plus/graph.md`“要测的”第 4 条（第一步：依赖图层面的签名变化与引用识别）：
//! 一个改动改了签名，另一个在途改动按旧签名新写了调用；改签名的一方先落地、后落地各测一遍，
//! 验证双方各自所在的文件、签名变化和调用行都能准确找出，且注释/字符串与仅改函数体不误报。

mod common;

use aigit_graph::{DefKind, Graph, RefKind, diff_signatures};
use common::Lab;

#[test]
fn test_4_signature_change_with_inflight_caller_sig_lands_first() {
    let lab = Lab::new("sig-lands-first");
    let base = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let wt_sig = lab.connect("sig");
    let wt_caller = lab.connect("caller");

    // A 改了 Rust/Python/TS 三个签名（名字还在），但另外只改了一个无关函数体。
    lab.write(
        &wt_sig,
        "src/api.rs",
        "pub struct Config {\n    pub retries: usize,\n}\n\npub fn compute(a: i32, scale: i32) -> i32 {\n    a * scale\n}\n",
    );
    lab.write(
        &wt_sig,
        "py/calc.py",
        "def calc(x: int, factor: int) -> int:\n    return x * factor\n",
    );
    lab.write(
        &wt_sig,
        "web/fmt.ts",
        "export function formatLabel(v: string, upper: boolean): string {\n    return upper ? v.toUpperCase() : v.trim();\n}\n",
    );
    let (_, sig_ver) = lab.publish(&wt_sig);

    // B 在新文件里按旧签名写了调用，同时在另一个文件里的注释和字符串里提到同名函数。
    lab.write(
        &wt_caller,
        "src/new_caller.rs",
        "use crate::api::compute;\n\npub fn caller_entry() -> i32 {\n    compute(7)\n}\n",
    );
    lab.write(
        &wt_caller,
        "src/notes.rs",
        "pub fn doc_only() -> &'static str {\n    // compute(1) in comment\n    \"compute(2) in string\"\n}\n",
    );
    let (_, caller_ver) = lab.publish(&wt_caller);

    let repo = lab.graph_repo();
    let g_base = Graph::build(&repo, &base).unwrap();
    let g_sig = Graph::build(&repo, &sig_ver).unwrap();
    let g_caller = Graph::build(&repo, &caller_ver).unwrap();

    // 双方都在途：检出全部 3 个签名变化，且能定位到 B 的调用文件和行号，忽略 notes.rs。
    let changes = diff_signatures(&g_base, &g_sig);
    assert_eq!(changes.len(), 3, "{changes:?}");
    let rs_change = changes.iter().find(|c| c.name == "compute").unwrap();
    assert_eq!(rs_change.path, "src/api.rs");
    assert_eq!(rs_change.kind, DefKind::Fn);
    assert_eq!(rs_change.old_signature, "pub fn compute(a: i32) -> i32");
    assert_eq!(
        rs_change.new_signature,
        "pub fn compute(a: i32, scale: i32) -> i32"
    );

    let caller_refs = g_caller.refs_of("compute");
    assert!(
        caller_refs
            .iter()
            .any(|r| r.path == "src/new_caller.rs" && r.kind == RefKind::Call && r.lines == vec![4])
    );
    assert!(
        !caller_refs.iter().any(|r| r.path == "src/notes.rs"),
        "comments/strings must not count as refs: {caller_refs:?}"
    );

    // 改签名的一方先落地 -> 主干有了新签名，在途的 caller 仍在 src/new_caller.rs 引用 `compute`。
    let main_after_sig = lab.land(&wt_sig);
    let g_main = Graph::build(&repo, &main_after_sig).unwrap();
    let landed_changes = diff_signatures(&g_base, &g_main);
    assert!(
        landed_changes
            .iter()
            .any(|c| c.name == "compute" && c.path == "src/api.rs")
    );
    assert!(
        g_caller
            .refs_of("compute")
            .iter()
            .any(|r| r.path == "src/new_caller.rs" && r.kind == RefKind::Call)
    );
}

#[test]
fn test_4_signature_change_with_inflight_caller_caller_lands_first() {
    let lab = Lab::new("caller-lands-first");
    let base = lab.git(&lab.repo(), &["rev-parse", common::MAIN]);
    let wt_sig = lab.connect("sig");
    let wt_caller = lab.connect("caller");

    // B 按旧签名新写调用并先落地。
    lab.write(
        &wt_caller,
        "src/new_caller.rs",
        "use crate::api::compute;\n\npub fn caller_entry() -> i32 {\n    compute(7)\n}\n",
    );
    let main_after_caller = lab.land(&wt_caller);

    // A 还在途，改了 `compute` 签名。
    lab.write(
        &wt_sig,
        "src/api.rs",
        "pub struct Config {\n    pub retries: usize,\n}\n\npub fn compute(a: i32, scale: i32) -> i32 {\n    a * scale\n}\n",
    );
    let (_, sig_ver) = lab.publish(&wt_sig);

    let repo = lab.graph_repo();
    let g_base = Graph::build(&repo, &base).unwrap();
    let g_main = Graph::build(&repo, &main_after_caller).unwrap();
    let g_sig = Graph::build(&repo, &sig_ver).unwrap();

    // A 的图相对基线检出 `src/api.rs` 上 `compute` 签名变了（给 A 挂话的目标文件）；
    // 主干图检出 `src/new_caller.rs` 第 4 行的新调用（以及原有的 `src/app.rs`）。
    let changes = diff_signatures(&g_base, &g_sig);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "src/api.rs");
    assert_eq!(changes[0].name, "compute");

    let main_refs = g_main.refs_of("compute");
    assert!(
        main_refs
            .iter()
            .any(|r| r.path == "src/new_caller.rs" && r.kind == RefKind::Call && r.lines == vec![4])
    );

    // 仅改函数体不改签名时，diff_signatures 报告 0 处变化。
    lab.write(
        &wt_sig,
        "src/api.rs",
        "pub struct Config {\n    pub retries: usize,\n}\n\npub fn compute(a: i32) -> i32 {\n    a + 42\n}\n",
    );
    let (_, body_only_ver) = lab.publish(&wt_sig);
    let g_body = Graph::build(&repo, &body_only_ver).unwrap();
    assert!(diff_signatures(&g_base, &g_body).is_empty());
}
