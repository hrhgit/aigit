//! 对应 `docs/plus/graph.md`“要测的”第 4 条（第一步：依赖图层面的签名变化与引用识别）：
//! 一个改动改了签名，另一个在途改动按旧签名新写了调用；改签名的一方先落地、后落地各测一遍，
//! 验证双方各自所在的文件、签名变化和调用行都能准确找出，且注释/字符串与仅改函数体不误报。

use crate::common;
use crate::common::Lab;
use aigit_graph::{DefKind, Graph, RefKind, diff_signatures};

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
        caller_refs.iter().any(|r| r.path == "src/new_caller.rs"
            && r.kind == RefKind::Call
            && r.lines == vec![4])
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
        main_refs.iter().any(|r| r.path == "src/new_caller.rs"
            && r.kind == RefKind::Call
            && r.lines == vec![4])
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

#[test]
fn diff_signatures_matches_methods_within_same_container_only() {
    let lab = Lab::new("sig-containers");
    let wt = lab.connect("c");
    lab.write(
        &wt,
        "src/multi.rs",
        "pub struct Foo;\npub struct Bar;\nimpl Foo {\n    pub fn new(a: i32) -> Self { Foo }\n}\nimpl Bar {\n    pub fn new(s: &str) -> Self { Bar }\n}\n",
    );
    let c1 = lab.land(&wt);

    // 删除 Foo::new，新增 Baz::new，并只修改 Bar::new 的签名：
    // 不应把 Foo::new 和 Baz::new 错配成签名变化，只应报 Bar::new。
    let wt2 = lab.connect("c2");
    lab.write(
        &wt2,
        "src/multi.rs",
        "pub struct Foo;\npub struct Bar;\npub struct Baz;\nimpl Bar {\n    pub fn new(s: &str, flag: bool) -> Self { Bar }\n}\nimpl Baz {\n    pub fn new(b: bool) -> Self { Baz }\n}\n",
    );
    let c2 = lab.land(&wt2);

    let repo = lab.graph_repo();
    let g1 = Graph::build(&repo, &c1).unwrap();
    let g2 = g1.update(&repo, &c2).unwrap();
    let changes = diff_signatures(&g1, &g2);
    assert_eq!(
        changes.len(),
        1,
        "只应匹配同一容器 Bar 内的 new：{changes:?}"
    );
    assert_eq!(changes[0].name, "new");
    assert_eq!(changes[0].container.as_deref(), Some("impl Bar"));
    assert_eq!(changes[0].old_signature, "pub fn new(s: &str) -> Self");
    assert_eq!(
        changes[0].new_signature,
        "pub fn new(s: &str, flag: bool) -> Self"
    );
}

fn write_caller_visible_base(lab: &Lab, wt: &std::path::Path) {
    lab.write(
        wt,
        "src/uprole.rs",
        "pub struct Machine;\npub struct Point { pub x: i32, pub y: i32 }\nimpl Machine {\n    fn send_hello(&self, link: &mut dyn Link, req: Value, record_alarms: bool) -> Result<Value> {\n        let _ = (link, req, record_alarms);\n        todo!()\n    }\n    pub fn consume(self, p: Point, at: u64) -> i32 {\n        let _ = (p, at);\n        0\n    }\n    pub fn borrow_ro(&self) -> i32 { 0 }\n}\npub fn sync_fn<T: Clone>(x: T) -> T { x }\n",
    );
    lab.write(
        wt,
        "py/svc.py",
        "def run(x: int, count: int = 1) -> int:\n    return x + count\n\ndef pos_only(a: int, /, b: str) -> str:\n    return b\n",
    );
    lab.write(
        wt,
        "web/svc.ts",
        "export function render(title: string, opts: Opts): string { return title; }\nexport function opt(a?: number): void {}\n",
    );
}

#[test]
fn diff_signatures_compares_caller_visible_parts_across_languages() {
    let lab = Lab::new("sig-caller-visible");
    let wt = lab.connect("base");
    write_caller_visible_base(&lab, &wt);
    let c1 = lab.land(&wt);

    // 仅改调用方不可见部分：Rust `mut`、形参改名、解构、`mut self`、折行；TS 改名/解构/折行；Python 仅位置参数改名与默认值微调。
    let wt2 = lab.connect("invisible");
    lab.write(
        &wt2,
        "src/uprole.rs",
        "pub struct Machine;\npub struct Point { pub x: i32, pub y: i32 }\nimpl Machine {\n    fn send_hello(\n        &self,\n        link: &mut dyn Link,\n        mut req: Value,\n        record_alarms: bool,\n    ) -> Result<Value> {\n        let _ = (link, &mut req, record_alarms);\n        todo!()\n    }\n    pub fn consume(mut self, Point { x, y }: Point, _at: u64) -> i32 { x + y }\n    pub fn borrow_ro(&self) -> i32 { 1 }\n}\npub fn sync_fn<T: Clone>(\n    item: T,\n) -> T { item }\n",
    );
    lab.write(
        &wt2,
        "py/svc.py",
        "def run(\n    x: int,\n    count: int = 2,\n) -> int:\n    return x + count\n\ndef pos_only(renamed_pos: int, /, b: str) -> str:\n    return b\n",
    );
    lab.write(
        &wt2,
        "web/svc.ts",
        "export function render(\n    heading: string,\n    { width }: Opts,\n): string { return heading; }\nexport function opt(count: number = 1): void {}\n",
    );
    let (_, c2) = lab.publish(&wt2);

    // 改动调用方可见部分：Rust `&self`→`&mut self`、`async fn`、泛型约束变化；Python 普通参数改名；TS 参数类型与可选性变化。
    let wt3 = lab.connect("visible");
    lab.write(
        &wt3,
        "src/uprole.rs",
        "pub struct Machine;\npub struct Point { pub x: i32, pub y: i32 }\nimpl Machine {\n    fn send_hello(&self, link: &mut dyn Link, req: Value, record_alarms: bool) -> Result<Value> {\n        let _ = (link, req, record_alarms);\n        todo!()\n    }\n    pub fn consume(self, p: Point, at: u64) -> i32 { let _ = (p, at); 0 }\n    pub fn borrow_ro(&mut self) -> i32 { 0 }\n}\npub async fn sync_fn<T: Clone + Send>(x: T) -> T { x }\n",
    );
    lab.write(
        &wt3,
        "py/svc.py",
        "def run(x: int, total: int = 1) -> int:\n    return x + total\n\ndef pos_only(a: int, /, b: str) -> str:\n    return b\n",
    );
    lab.write(
        &wt3,
        "web/svc.ts",
        "export function render(title: number, opts: Opts): string { return String(title); }\nexport function opt(a: number): void {}\n",
    );
    let (_, c3) = lab.publish(&wt3);

    let repo = lab.graph_repo();
    let g1 = Graph::build(&repo, &c1).unwrap();
    let g2 = g1.update(&repo, &c2).unwrap();
    let g3 = g1.update(&repo, &c3).unwrap();

    let invisible = diff_signatures(&g1, &g2);
    assert!(
        invisible.is_empty(),
        "调用方不可见的绑定/改名/折行改动不应报签名变化：{invisible:?}"
    );

    let visible = diff_signatures(&g1, &g3);
    let mut names: Vec<&str> = visible.iter().map(|c| c.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        vec!["borrow_ro", "opt", "render", "run", "sync_fn"],
        "调用方可见的接收者/async/约束/Python参数名/TS类型与可选性变化必须全部检出：{visible:?}"
    );
}
