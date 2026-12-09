//! 插件零散第二轮（一）：crosscheck 判准回归测试。
//! 覆盖：
//! 1. 字段不是调用（`x.name`、结构体字面量/模式里的 `name:` 与简写 `name,`、宏内与宏外、Python/TS 链式字段访问）；
//! 2. “名字整个没了”看对方整棵树同语言文件（`mail.rs` → `mail/mod.rs` 挪文件不算删）；
//! 3. 只拿同语言文件配对（Markdown 删 `Protocol` 不撞 Rust，Rust 删函数不撞 Markdown）；
//! 4. kmisc W09/W18 漏报复现（`aigit-core` 删 `pub(crate) fn snapshot`，他包同名 `snapshot` 方法/模块不遮蔽命中）。

mod common;
use common::Lab;
use std::path::Path;

fn write_and_publish(lab: &Lab, wt: &Path, path: &str, body: &str) -> String {
    lab.write(wt, path, body);
    lab.publish(wt)
}

#[test]
fn struct_fields_patterns_and_field_accesses_are_not_calls() {
    let lab = Lab::new("acc-fields");
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[package]\nname = \"agent-sim\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "src/timing.rs",
        "pub fn land(v: u32) -> bool { v > 0 }\n",
    );
    lab.write(
        &r,
        "src/turn.rs",
        "pub struct TurnPlan { pub land: bool }\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "timing"]);
    lab.aigit(&r, &["status"]);

    let sig_chg = lab.connect("sig-chg");
    let fields_only = lab.connect("fields-only");
    let real_caller = lab.connect("real-caller");

    let c_sig = write_and_publish(
        &lab,
        &sig_chg,
        "src/timing.rs",
        "pub fn land(v: u32, force: bool) -> bool { v > 0 && force }\n",
    );

    // 复现 landmore 误报：结构体字面量 `land: true,`、简写 `land,`、模式解构、宏内与字段访问 `p.land`。
    write_and_publish(
        &lab,
        &fields_only,
        "src/turn.rs",
        r#"pub struct TurnPlan { pub land: bool }
fn check_macro_only(p: TurnPlan) -> bool {
    assert_eq!(p, TurnPlan { land: true, });
    assert!(matches!(p, TurnPlan { land: true, .. }));
    assert!(matches!(p, TurnPlan { land, .. }));
    p.land
}
fn check(p: TurnPlan) -> bool {
    let direct = TurnPlan { land: true };
    let short = TurnPlan { land };
    let TurnPlan { land: flag } = direct;
    let TurnPlan { land } = short;
    assert_eq!(p, TurnPlan { land, });
    assert!(p.land && flag && land && check_macro_only(p));
    p.land
}
"#,
    );

    let c_real = write_and_publish(
        &lab,
        &real_caller,
        "src/caller.rs",
        "fn run() -> bool {\n    crate::timing::land(1)\n}\n",
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "字段不是调用，只应命中真实调用：{hits:?}");
    assert_eq!(hits[0]["kind"], "signature");
    assert_eq!(hits[0]["key"], "land");
    assert_eq!(hits[0]["change"], c_real.as_str());
    assert_eq!(hits[0]["other"], c_sig.as_str());
    assert_eq!(hits[0]["at"]["file"], "src/caller.rs");
}

#[test]
fn python_and_ts_chained_field_access_is_not_call() {
    let lab = Lab::new("acc-py-ts-fields");
    let r = lab.repo();
    lab.write(
        &r,
        "pkg/api.py",
        "def py_run(x: int) -> int:\n    return x\n",
    );
    lab.write(
        &r,
        "web/api.ts",
        "export function ts_run(x: number): number { return x; }\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "py-ts"]);
    lab.aigit(&r, &["status"]);

    let chg = lab.connect("chg");
    let field_u = lab.connect("field-u");
    let call_u = lab.connect("call-u");

    lab.write(
        &chg,
        "pkg/api.py",
        "def py_run(x: int, y: int) -> int:\n    return x + y\n",
    );
    let c_chg = write_and_publish(
        &lab,
        &chg,
        "web/api.ts",
        "export function ts_run(x: number, y: number): number { return x + y; }\n",
    );

    lab.write(
        &field_u,
        "pkg/use_fields.py",
        "class Box:\n    def f(self, item):\n        a = self.inner.py_run\n        b = item.inner.py_run\n        c = get_box().py_run\n        return (a, b, c)\n",
    );
    write_and_publish(
        &lab,
        &field_u,
        "web/use_fields.ts",
        "class Box {\n  f(item: any) {\n    const a = this.inner.ts_run;\n    const b = item.inner.ts_run;\n    const c = getBox().ts_run;\n    return [a, b, c];\n  }\n}\n",
    );

    lab.write(
        &call_u,
        "pkg/use_call.py",
        "def g():\n    return py_run(1)\n",
    );
    let c_call = write_and_publish(
        &lab,
        &call_u,
        "web/use_call.ts",
        "export function g() { return ts_run(1); }\n",
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(
        hits.len(),
        2,
        "只应命中 Python/TS 真实调用，不含链式字段：{hits:?}"
    );
    assert!(hits.iter().all(|h| h["change"] == c_call.as_str()));
    assert!(hits.iter().all(|h| h["other"] == c_chg.as_str()));
}

#[test]
fn moving_symbol_across_files_in_same_language_is_not_deleted() {
    let lab = Lab::new("acc-move-file");
    let r = lab.repo();
    lab.write(
        &r,
        "src/mail.rs",
        "pub struct MailBox;\nimpl MailBox {\n    fn select_cols(&self) -> String { String::new() }\n    pub fn list(&self) -> String { self.select_cols() }\n}\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "mail"]);
    lab.aigit(&r, &["status"]);

    let mover = lab.connect("mover");
    let caller = lab.connect("caller");

    // mover 把 mail.rs 拆挪到 mail/mod.rs（同语言整棵树里仍有 select_cols 定义）。
    lab.remove(&mover, "src/mail.rs");
    write_and_publish(
        &lab,
        &mover,
        "src/mail/mod.rs",
        "pub struct MailBox;\nimpl MailBox {\n    fn select_cols(&self) -> String { String::new() }\n    pub fn list(&self) -> String { self.select_cols() }\n}\n",
    );

    write_and_publish(
        &lab,
        &caller,
        "src/mail/extra.rs",
        "impl super::MailBox {\n    pub fn extra(&self) -> String { self.select_cols() }\n}\n",
    );

    lab.check();
    assert!(
        lab.active().is_empty(),
        "把函数从 mail.rs 挪进 mail/mod.rs 不算删掉：{}",
        lab.status()
    );

    // caller 先落地（main_uses 方向）同样不算删掉。
    lab.land(&caller);
    lab.check();
    assert!(
        lab.active().is_empty(),
        "caller 先落地后，mover 挪文件仍不算删掉：{}",
        lab.status()
    );
}

#[test]
fn cross_language_markdown_and_rust_never_pair_either_way() {
    let lab = Lab::new("acc-same-lang");
    let r = lab.repo();
    lab.write(&r, "docs/dsh.md", "# Protocol\n\nProtocol details.\n");
    lab.write(&r, "docs/guide.md", "Mentions old_helper in docs.\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "docs"]);
    lab.aigit(&r, &["status"]);

    let del_md = lab.connect("del-md");
    let add_rs = lab.connect("add-rs");
    let del_rs = lab.connect("del-rs");
    let add_md = lab.connect("add-md");
    let use_rs = lab.connect("use-rs");

    // 1. Markdown 删掉标题词 `Protocol`，Rust 新加枚举变体 `Protocol(String)`：不配对！
    write_and_publish(&lab, &del_md, "docs/dsh.md", "# Wire\n\nWire details.\n");
    write_and_publish(
        &lab,
        &add_rs,
        "src/link.rs",
        "pub enum LinkErr {\n    Protocol(String),\n}\n",
    );

    // 2. Rust 删掉 `old_helper`（docs/guide.md 里仍有这个词！），另一方在 Markdown 写 `old_helper` 不配对，
    //    但另一方在 Rust 调 `old_helper()` 必须命中（不能被 docs/guide.md 遮蔽成“树里还有”）！
    let c_del_rs = write_and_publish(&lab, &del_rs, "src/lib.rs", "pub fn keep_me() {}\n");
    write_and_publish(
        &lab,
        &add_md,
        "docs/notes.md",
        "See old_helper for history.\n",
    );
    let c_use_rs = write_and_publish(
        &lab,
        &use_rs,
        "src/caller.rs",
        "fn call_it() {\n    old_helper();\n}\n",
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(
        hits.len(),
        1,
        "跨语言 Markdown/Rust 互不配对，且 Markdown 残留不遮蔽 Rust 删除：{hits:?}"
    );
    assert_eq!(hits[0]["key"], "old_helper");
    assert_eq!(hits[0]["change"], c_use_rs.as_str());
    assert_eq!(hits[0]["other"], c_del_rs.as_str());
    assert_eq!(hits[0]["at"]["file"], "src/caller.rs");

    // del_md 落地后同样不误报到 Rust。
    lab.land(&del_md);
    lab.check();
    assert_eq!(lab.active().len(), 1, "{}", lab.status());
}

fn seed_snapshot_workspace(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/aigit-core\", \"crates/aigit\", \"aigit-plus/aigit-readfs\", \"aigit-plus/aigit-agent\"]\n",
    );
    lab.write(
        &r,
        "crates/aigit-core/Cargo.toml",
        "[package]\nname = \"aigit-core\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "crates/aigit-core/src/events.rs",
        "pub struct Store;\npub(crate) fn snapshot<T>(store: &Store, f: impl FnOnce(&Store) -> T) -> T {\n    f(store)\n}\npub fn events(store: &Store) -> usize {\n    snapshot(store, |_| 1)\n}\n",
    );
    lab.write(
        &r,
        "crates/aigit/Cargo.toml",
        "[package]\nname = \"aigit\"\nversion = \"0.1.0\"\n[dependencies]\naigit-core = { path = \"../aigit-core\" }\n",
    );
    lab.write(&r, "crates/aigit/src/workdir/mod.rs", "mod snapshot;\n");
    lab.write(
        &r,
        "crates/aigit/src/workdir/snapshot.rs",
        "pub struct WorkDir;\nimpl WorkDir {\n    pub(super) fn snapshot(&mut self) -> usize { 0 }\n}\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/Cargo.toml",
        "[package]\nname = \"aigit-readfs\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/src/record.rs",
        "pub struct Recorder;\nimpl Recorder {\n    pub fn snapshot(&self) -> usize { 0 }\n}\nfn demo(r: &Recorder) -> usize { r.snapshot() }\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-agent/Cargo.toml",
        "[package]\nname = \"aigit-agent\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-agent/src/core/mod.rs",
        "mod snapshot;\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-agent/src/core/use_snap.rs",
        "use super::snapshot::Snap;\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "workspace with snapshot"]);
    lab.aigit(&r, &["status"]);
}

/// 复现 kmisc W09 (`8ecf13f49`) vs W18 (`163ebb486`) 漏报：
/// `crates/aigit-core/src/events.rs` 删 `pub(crate) fn snapshot`，
/// 其他 crate 里存在无关同名 `mod snapshot;` / `pub fn snapshot(&self)`，
/// W18 在同文件新加自由调用 `snapshot(store, ...)`。
/// 无论两方都在途、W18 先落地（含 kmisc sync 后行号偏移）、还是 W09 先落地，都必须命中。
#[test]
fn unrelated_crate_snapshot_symbols_do_not_hide_core_free_fn_deletion() {
    let lab = Lab::new("acc-w09-w18-snapshot");
    seed_snapshot_workspace(&lab);

    let kmisc = lab.connect("kmisc");
    let w18 = lab.connect("w18");
    let w18_b = lab.connect("w18-b");

    // kmisc (W09) 删掉 events.rs 里的 `pub(crate) fn snapshot` 并改用 `read_snapshot`。
    let c_kmisc = write_and_publish(
        &lab,
        &kmisc,
        "crates/aigit-core/src/events.rs",
        "pub struct Store;\nimpl Store {\n    pub(crate) fn read_snapshot<T>(&self, f: impl FnOnce(&Store) -> T) -> T { f(self) }\n}\npub fn events(store: &Store) -> usize {\n    store.read_snapshot(|_| 1)\n}\n",
    );
    // W18 在同一个文件尾部新增 `scan_kinds` 调用 `snapshot(store, ...)`；
    // 另一个在途改动 w18_b 新增另一函数 `scan_other` 调 `snapshot`，确保 W18 落地后它仍在途。
    let w18_body = "pub struct Store;\npub(crate) fn snapshot<T>(store: &Store, f: impl FnOnce(&Store) -> T) -> T {\n    f(store)\n}\npub fn events(store: &Store) -> usize {\n    snapshot(store, |_| 1)\n}\npub fn scan_kinds(store: &Store) -> usize {\n    snapshot(store, |_| 2)\n}\n";
    let w18_b_body = "pub struct Store;\npub(crate) fn snapshot<T>(store: &Store, f: impl FnOnce(&Store) -> T) -> T {\n    f(store)\n}\npub fn events(store: &Store) -> usize {\n    snapshot(store, |_| 1)\n}\npub fn scan_other(store: &Store) -> usize {\n    snapshot(store, |_| 3)\n}\n";
    let c_w18 = write_and_publish(&lab, &w18, "crates/aigit-core/src/events.rs", w18_body);
    let c_w18_b = write_and_publish(&lab, &w18_b, "crates/aigit-core/src/events.rs", w18_b_body);

    // 1. 两方都在途：必须命中！
    lab.check();
    let hits = lab.active();
    assert!(
        hits.iter().any(|h| h["kind"] == "name"
            && h["key"] == "snapshot"
            && h["change"] == c_w18.as_str()
            && h["other"] == c_kmisc.as_str()
            && h["other_landed"] == false),
        "两方在途时应命中 snapshot 删除，不被其他包同名符号遮蔽：{hits:?}"
    );

    // 2. W18 先落地：命中转记在 kmisc（deletes=true）！
    lab.land(&w18);
    lab.check();
    let hits2 = lab.active();
    assert!(
        hits2.iter().any(|h| h["kind"] == "name"
            && h["key"] == "snapshot"
            && h["change"] == c_kmisc.as_str()
            && h["other"] == c_w18.as_str()
            && h["deletes"] == true
            && h["other_landed"] == true),
        "W18 落地后应报 kmisc 删了 snapshot 而主干新写代码在用：{hits2:?}"
    );

    // 3. kmisc 执行 sync（git 干净合并 events.rs，scan_kinds 里仍调 snapshot 且行号前移）：仍必须命中！
    lab.aigit(&kmisc, &["sync"]);
    lab.check();
    let hits3 = lab.active();
    assert!(
        hits3.iter().any(|h| h["kind"] == "name"
            && h["key"] == "snapshot"
            && h["change"] == c_kmisc.as_str()
            && h["deletes"] == true),
        "kmisc sync 干净合并后未改 scan_kinds，仍应命中：{hits3:?}"
    );

    // 4. kmisc 把 scan_kinds 改成 store.read_snapshot 后命中消失；随后 kmisc 落地，w18_b 应看到主干已删 snapshot！
    write_and_publish(
        &lab,
        &kmisc,
        "crates/aigit-core/src/events.rs",
        "pub struct Store;\nimpl Store {\n    pub(crate) fn read_snapshot<T>(&self, f: impl FnOnce(&Store) -> T) -> T { f(self) }\n}\npub fn events(store: &Store) -> usize {\n    store.read_snapshot(|_| 1)\n}\npub fn scan_kinds(store: &Store) -> usize {\n    store.read_snapshot(|_| 2)\n}\n",
    );
    lab.check();
    assert!(
        !lab.active()
            .iter()
            .any(|h| h["key"] == "snapshot" && h["change"] == c_kmisc.as_str()),
        "kmisc 修好 scan_kinds 后不再命中：{}",
        lab.status()
    );

    lab.land(&kmisc);
    lab.check();
    let hits4 = lab.active();
    assert!(
        hits4.iter().any(|h| h["kind"] == "name"
            && h["key"] == "snapshot"
            && h["change"] == c_w18_b.as_str()
            && h["other"] == c_kmisc.as_str()
            && h["other_landed"] == true
            && h["deletes"] == false),
        "W09 落地后，在途的 w18_b 应被报主干已删 snapshot：{hits4:?}"
    );
}

fn seed_spread_readfs_workspace(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/aigit\", \"aigit-plus/aigit-readfs\"]\n",
    );
    lab.write(
        &r,
        "crates/aigit/Cargo.toml",
        "[package]\nname = \"aigit\"\nversion = \"0.1.0\"\n",
    );
    lab.write(&r, "crates/aigit/src/workdir/mod.rs", "mod spread;\n");
    lab.write(
        &r,
        "crates/aigit/src/workdir/spread.rs",
        "mod sub;\nenum Carry {\n    Brought,\n    Skipped,\n    Retry,\n}\nfn carry(busy: bool) -> Carry {\n    if busy { Carry::Retry } else { Carry::Skipped }\n}\n",
    );
    lab.write(
        &r,
        "crates/aigit/src/workdir/spread/sub.rs",
        "use super::Carry;\npub(super) fn ok(c: Carry) -> bool { matches!(c, Carry::Brought) }\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/Cargo.toml",
        "[package]\nname = \"aigit-readfs\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/src/cli/run.rs",
        "pub(crate) fn run() -> i32 { 0 }\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "spread and readfs"]);
    lab.aigit(&r, &["status"]);
}

/// 复现 kmisc 旧误报：`crates/aigit/src/workdir/spread.rs` 删掉私有枚举变体 `Carry::Skipped`，
/// `aigit-plus/aigit-readfs/src/cli/run.rs` 并行新增私有 `enum ChildOutcome { Skipped(i32), .. }`
/// 并使用 `ChildOutcome::Skipped(sig)`。按同语言加可见性与限定路径核对，三种时序下都不应报到 readfs；
/// 同模块子模块 `spread/sub.rs` 使用 `Carry::Skipped` 仍须命中。
#[test]
fn deleting_private_skipped_in_spread_does_not_hit_readfs_child_outcome_skipped() {
    let lab = Lab::new("acc-kmisc-skipped");
    seed_spread_readfs_workspace(&lab);

    let spread = lab.connect("spread");
    let readfs = lab.connect("readfs");
    let readfs2 = lab.connect("readfs2");
    let sub_user = lab.connect("sub-user");

    let readfs_src = "enum ChildOutcome {\n    Skipped(i32),\n    Ran(i32),\n}\nfn exec(sig: Option<i32>) -> ChildOutcome {\n    use ChildOutcome::Skipped;\n    if let Some(s) = sig { return ChildOutcome::Skipped(s); }\n    let _ = Skipped(0);\n    ChildOutcome::Ran(0)\n}\nfn code(o: ChildOutcome) -> i32 {\n    match o {\n        ChildOutcome::Skipped(sig) => 128 + sig,\n        ChildOutcome::Ran(c) => c,\n    }\n}\n";

    let c_spread = write_and_publish(
        &lab,
        &spread,
        "crates/aigit/src/workdir/spread.rs",
        "mod sub;\nfn carry(busy: bool) -> bool {\n    busy\n}\n",
    );
    let c_readfs = write_and_publish(
        &lab,
        &readfs,
        "aigit-plus/aigit-readfs/src/cli/run.rs",
        readfs_src,
    );
    let c_readfs2 = write_and_publish(
        &lab,
        &readfs2,
        "aigit-plus/aigit-readfs/src/cli/run.rs",
        readfs_src,
    );
    let c_sub = write_and_publish(
        &lab,
        &sub_user,
        "crates/aigit/src/workdir/spread/sub.rs",
        "use super::Carry;\npub(super) fn ok(c: Carry) -> bool { matches!(c, Carry::Brought | Carry::Skipped) }\n",
    );

    // 1. 两方都在途：绝不报到 readfs，但子模块 spread/sub.rs 使用 Carry::Skipped 必须命中。
    lab.check();
    let hits1 = lab.active();
    assert!(
        !hits1.iter().any(|h| h["change"] == c_readfs.as_str()
            || h["change"] == c_readfs2.as_str()
            || h["other"] == c_readfs.as_str()
            || h["other"] == c_readfs2.as_str()),
        "spread 删私有 Skipped 不应误报到 readfs 的 ChildOutcome::Skipped：{hits1:?}"
    );
    assert!(
        hits1.iter().any(|h| h["kind"] == "name"
            && h["key"] == "Skipped"
            && h["change"] == c_sub.as_str()
            && h["other"] == c_spread.as_str()),
        "同模块子模块 spread/sub.rs 使用 Carry::Skipped 仍应命中：{hits1:?}"
    );

    // 2. readfs 先落地（main_uses 方向）：spread 删私有 Skipped 仍不应被主干里 readfs 的 ChildOutcome::Skipped 误报；
    //    spread 跟上主干后树里虽出现 readfs 的 ChildOutcome::Skipped，也不遮蔽对同模块 sub_user 的命中。
    lab.land(&readfs);
    lab.check();
    let hits2 = lab.active();
    assert!(
        !hits2
            .iter()
            .any(|h| h["change"] == c_spread.as_str() && h["key"] == "Skipped"),
        "readfs 先落地后，spread 删私有 Skipped 不应命中主干的 ChildOutcome::Skipped：{hits2:?}"
    );
    lab.aigit(&spread, &["sync"]);
    lab.check();
    let hits2b = lab.active();
    assert!(
        !hits2b
            .iter()
            .any(|h| h["change"] == c_spread.as_str() && h["key"] == "Skipped"),
        "spread sync 后仍不应被 readfs 的 ChildOutcome::Skipped 误报：{hits2b:?}"
    );
    assert!(
        hits2b
            .iter()
            .any(|h| h["key"] == "Skipped" && h["change"] == c_sub.as_str()),
        "readfs 里的私有 ChildOutcome::Skipped 不应遮蔽 spread 删 Carry::Skipped 对 sub_user 的命中：{hits2b:?}"
    );

    // 3. spread 落地后（主干删名方向）：在途的 readfs2 仍不应被误报，而 sub_user 仍命中且 other_landed=true。
    lab.land(&spread);
    lab.check();
    let hits3 = lab.active();
    assert!(
        !hits3.iter().any(|h| h["change"] == c_readfs2.as_str()),
        "spread 落地后，在途的 readfs2 不应被误报：{hits3:?}"
    );
    assert!(
        hits3.iter().any(|h| h["kind"] == "name"
            && h["key"] == "Skipped"
            && h["change"] == c_sub.as_str()
            && h["other"] == c_spread.as_str()
            && h["other_landed"] == true),
        "spread 落地后，sub_user 使用 Carry::Skipped 应转为 other_landed=true：{hits3:?}"
    );
}
