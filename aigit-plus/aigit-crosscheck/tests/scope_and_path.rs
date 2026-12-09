//! 规则 1–3 与两个真实误报的回归测试：
//! 1. 整词匹配（`note_seen` 不算 `seen`；宏里 `s.session.seen` 字段访问不算函数调用）；
//! 2. 按可见性定范围（私有仅本模块及子模块、`pub(crate)` 仅同包、`pub` 同包加依赖方包）；
//! 3. 写成路径 `A::B` 时前缀 `A` 必须对上符号所属（类型名或模块名）。

mod common;
use common::Lab;
use std::path::Path;

fn write_and_publish(lab: &Lab, wt: &Path, path: &str, body: &str) -> String {
    lab.write(wt, path, body);
    lab.publish(wt)
}

/// 建多包工作区：`crates/core_pkg`、`crates/app_pkg`（依赖 `core_pkg`）、`crates/other_pkg`（独立）。
fn setup_multi_crate(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/core_pkg\", \"crates/app_pkg\", \"crates/other_pkg\"]\n",
    );
    lab.write(
        &r,
        "crates/core_pkg/Cargo.toml",
        "[package]\nname = \"core-pkg\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "crates/core_pkg/src/lib.rs",
        "pub(crate) fn crate_only(x: u32) -> u32 { x }\npub fn public_api(x: u32) -> u32 { x }\n",
    );
    lab.write(
        &r,
        "crates/core_pkg/src/alpha.rs",
        "fn secret_step(x: u32) -> u32 { x }\n\npub enum Carry {\n    Brought,\n    Skipped,\n}\n\npub struct Foo;\nimpl Foo {\n    pub fn build(x: u32) -> u32 { x }\n}\n\npub fn mod_helper(x: u32) -> u32 { x }\n",
    );
    lab.write(
        &r,
        "crates/core_pkg/src/workdir/mod.rs",
        "fn dir_secret(x: u32) -> u32 { x }\n",
    );
    lab.write(
        &r,
        "crates/app_pkg/Cargo.toml",
        "[package]\nname = \"app-pkg\"\nversion = \"0.1.0\"\n[dependencies]\ncore-pkg = { path = \"../core_pkg\" }\n",
    );
    lab.write(&r, "crates/app_pkg/src/main.rs", "fn main() {}\n");
    lab.write(
        &r,
        "crates/other_pkg/Cargo.toml",
        "[package]\nname = \"other-pkg\"\nversion = \"0.1.0\"\n",
    );
    lab.write(&r, "crates/other_pkg/src/main.rs", "fn main() {}\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "multi-crate workspace"]);
    lab.aigit(&r, &["status"]);
}

/// 真实案例 1：`hook.rs` 改 `pub(super) fn seen` 签名，不应把 `s.note_seen(...)` 或宏里的
/// `s.session.seen[MAIN]` 当成在调旧签名；同父模块里真调 `hook::seen(...)` 的仍应命中。
#[test]
fn real_seen_sig_change_ignores_note_seen_and_macro_field() {
    let lab = Lab::new("real-seen-sig");
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[package]\nname = \"agent-sim\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "src/core/hook.rs",
        "pub(super) fn seen(a: u32) -> Result<bool, String> { Ok(a > 0) }\n",
    );
    lab.write(&r, "src/core/agents.rs", "pub fn init() {}\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "agent-sim"]);
    lab.aigit(&r, &["status"]);

    let changer = lab.connect("changer");
    let note_user = lab.connect("note-user");
    let real_user = lab.connect("real-user");

    let c_chg = write_and_publish(
        &lab,
        &changer,
        "src/core/hook.rs",
        "pub(super) fn seen(a: u32) -> Result<(), String> { let _ = a; Ok(()) }\n",
    );
    write_and_publish(
        &lab,
        &note_user,
        "src/core/agents.rs",
        "fn test_seen() {\n    s.note_seen(\"b\", \"h1\", &[\"x\"]);\n    assert!(!s.session.seen[MAIN].contains_key(\"Cargo.toml\"));\n}\n",
    );
    let c_real = write_and_publish(
        &lab,
        &real_user,
        "src/core/caller.rs",
        "fn call_it() {\n    let _ = hook::seen(1);\n}\n",
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "只应命中真实调用 hook::seen：{hits:?}");
    assert_eq!(hits[0]["kind"], "signature");
    assert_eq!(hits[0]["key"], "seen");
    assert_eq!(hits[0]["change"], c_real.as_str());
    assert_eq!(hits[0]["other"], c_chg.as_str());
    assert_eq!(hits[0]["at"]["file"], "src/core/caller.rs");
}

/// 真实案例 2：`crates/aigit/src/workdir/spread.rs` 删私有 `enum Carry { Skipped }`，
/// 不应报到独立包 `aigit-plus/aigit-readfs/src/cli/run.rs` 里的 `ChildOutcome::Skipped`。
#[test]
fn real_spread_private_skipped_never_hits_readfs_child_outcome_skipped() {
    let lab = Lab::new("real-spread-skipped");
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
    lab.write(
        &r,
        "crates/aigit/src/workdir/spread.rs",
        "enum Carry {\n    Brought,\n    Skipped,\n    Retry,\n}\n\nfn carry() -> Carry {\n    Carry::Skipped\n}\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/Cargo.toml",
        "[package]\nname = \"aigit-readfs\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/src/cli/run.rs",
        "pub fn run() {}\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "spread+readfs"]);
    lab.aigit(&r, &["status"]);

    let spread = lab.connect("spread");
    let readfs = lab.connect("readfs");

    write_and_publish(
        &lab,
        &spread,
        "crates/aigit/src/workdir/spread.rs",
        "fn carry() -> bool {\n    false\n}\n",
    );
    write_and_publish(
        &lab,
        &readfs,
        "aigit-plus/aigit-readfs/src/cli/run.rs",
        "enum ChildOutcome {\n    Skipped(i32),\n    Ran(i32),\n}\n\nfn handle(sig: i32) -> ChildOutcome {\n    if sig > 0 {\n        return ChildOutcome::Skipped(sig);\n    }\n    ChildOutcome::Ran(0)\n}\n\nfn code(o: ChildOutcome) -> i32 {\n    match o {\n        ChildOutcome::Skipped(sig) => 128 + sig,\n        ChildOutcome::Ran(st) => st,\n    }\n}\n",
    );

    // 两方都在途（names 路径）：不得误报。
    lab.check();
    assert!(
        lab.active().is_empty(),
        "两方在途时 spread 删私有 Skipped 不应撞上 readfs 的 ChildOutcome::Skipped：{}",
        lab.status()
    );

    // readfs 先落地（main_uses 路径，精确复现线上误报）：仍不得误报。
    lab.land(&readfs);
    lab.check();
    assert!(
        lab.active().is_empty(),
        "readfs 先落地后 spread 删私有 Skipped 仍不应误报：{}",
        lab.status()
    );
}

/// 规则 1：整词匹配——`note_seen` / `seen_all` 不算 `seen`；完整标识符 `seen` 算。
#[test]
fn rule1_whole_word_match_positive_and_negative() {
    let lab = Lab::new("rule1-whole-word");
    let r = lab.repo();
    lab.write(
        &r,
        "src/lib.rs",
        "pub fn seen(x: u32) -> u32 { x }\npub fn keep_me() {}\n",
    );
    lab.write(&r, "notes/tokens.txt", "legacy_tok\n");
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "word-base"]);
    lab.aigit(&r, &["status"]);

    let chg = lab.connect("chg");
    let neg = lab.connect("neg");
    let pos = lab.connect("pos");

    let c_chg = write_and_publish(
        &lab,
        &chg,
        "src/lib.rs",
        "pub fn seen(x: u32, y: u32) -> u32 { x + y }\npub fn keep_me() {}\n",
    );
    lab.write(&chg, "notes/tokens.txt", "other_tok\n");
    lab.publish(&chg);

    // 不报：只含子串 `note_seen`、`seen_all`、`my_legacy_tok`。
    lab.write(
        &neg,
        "src/neg.rs",
        "fn f() {\n    let _ = note_seen(1);\n    let _ = seen_all(1);\n}\n",
    );
    write_and_publish(&lab, &neg, "notes/neg.txt", "my_legacy_tok\n");

    // 该报：整词 `seen(1)` 和非图文件整词 `legacy_tok`。
    lab.write(&pos, "src/pos.rs", "fn f() {\n    let _ = seen(1);\n}\n");
    let c_pos = write_and_publish(&lab, &pos, "notes/pos.txt", "call legacy_tok here\n");

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 2, "只应命中整词 pos 的两条：{hits:?}");
    assert!(hits.iter().all(|h| h["change"] == c_pos.as_str()));
    assert!(hits.iter().all(|h| h["other"] == c_chg.as_str()));
    assert!(
        hits.iter()
            .any(|h| h["kind"] == "signature" && h["key"] == "seen")
    );
    assert!(
        hits.iter()
            .any(|h| h["kind"] == "name" && h["key"] == "legacy_tok")
    );

    // 主干归因同样按整词：`seen` 落地后，`note_seen` 后落到同一文件时仍应归因到 `seen` 那次改动。
    let r = lab.repo();
    lab.write(&r, "src/shared.rs", "pub fn marker() {}\n");
    lab.git(&r, &["add", "src/shared.rs"]);
    lab.git(&r, &["commit", "-q", "-m", "shared"]);
    lab.aigit(&r, &["status"]);
    let w_chg = lab.connect("w-chg");
    let w_seen = lab.connect("w-seen");
    let w_note = lab.connect("w-note");
    write_and_publish(
        &lab,
        &w_chg,
        "src/lib.rs",
        "pub fn seen(x: u32, y: u32) -> u32 { x + y }\npub fn keep_me() {}\n",
    );
    let c_seen = write_and_publish(
        &lab,
        &w_seen,
        "src/shared.rs",
        "pub fn marker() {}\nfn use_real() { let _ = seen(1); }\n",
    );
    lab.land(&w_seen);
    lab.aigit(&w_note, &["sync"]);
    write_and_publish(
        &lab,
        &w_note,
        "src/shared.rs",
        "pub fn marker() {}\nfn use_real() { let _ = seen(1); }\nfn use_other() { let _ = note_seen(2); }\n",
    );
    lab.land(&w_note);
    lab.check();
    let del_hit = lab
        .active()
        .into_iter()
        .find(|h| h["kind"] == "signature" && h["key"] == "seen" && h["deletes"] == true)
        .expect("expected main-uses signature hit for seen");
    assert_eq!(
        del_hit["other"],
        c_seen.as_str(),
        "主干归因应找到整词加 seen 的改动，而非后加 note_seen 的改动：{del_hit}"
    );
}

/// 规则 2：按可见性定范围——私有（仅本模块及子模块）、`pub(crate)`（仅同包）、`pub`（同包及依赖包）。
#[test]
fn rule2_visibility_private_pub_crate_and_pub() {
    let lab = Lab::new("rule2-visibility");
    setup_multi_crate(&lab);

    let chg = lab.connect("chg");
    let priv_neg = lab.connect("priv-neg");
    let priv_pos = lab.connect("priv-pos");
    let mod_pos = lab.connect("mod-pos");
    let crate_neg = lab.connect("crate-neg");
    let crate_pos = lab.connect("crate-pos");
    let pub_neg = lab.connect("pub-neg");
    let pub_pos = lab.connect("pub-pos");

    // 改签名：私有 `secret_step`、`dir_secret`，`pub(crate) crate_only`，`pub public_api`。
    lab.write(
        &chg,
        "crates/core_pkg/src/alpha.rs",
        "fn secret_step(x: u32, y: u32) -> u32 { x + y }\n\npub enum Carry {\n    Brought,\n    Skipped,\n}\n\npub struct Foo;\nimpl Foo {\n    pub fn build(x: u32) -> u32 { x }\n}\n\npub fn mod_helper(x: u32) -> u32 { x }\n",
    );
    lab.write(
        &chg,
        "crates/core_pkg/src/workdir/mod.rs",
        "fn dir_secret(x: u32, y: u32) -> u32 { x + y }\n",
    );
    let c_chg = write_and_publish(
        &lab,
        &chg,
        "crates/core_pkg/src/lib.rs",
        "pub(crate) fn crate_only(x: u32, y: u32) -> u32 { x + y }\npub fn public_api(x: u32, y: u32) -> u32 { x + y }\n",
    );

    // 私有不报：同包兄弟文件 `beta.rs` 看不到 `alpha.rs` 的私有 `secret_step` 和 `workdir/mod.rs` 的 `dir_secret`。
    write_and_publish(
        &lab,
        &priv_neg,
        "crates/core_pkg/src/beta.rs",
        "fn f() {\n    let _ = secret_step(1);\n    let _ = dir_secret(1);\n}\n",
    );
    // 私有该报：`alpha.rs` 的子模块 `alpha/sub.rs` 看得到 `secret_step`。
    let c_priv_pos = write_and_publish(
        &lab,
        &priv_pos,
        "crates/core_pkg/src/alpha/sub.rs",
        "fn f() {\n    let _ = super::secret_step(1);\n}\n",
    );
    // 私有该报：`workdir/mod.rs` 的子模块 `workdir/child.rs` 看得到 `dir_secret`。
    let c_mod_pos = write_and_publish(
        &lab,
        &mod_pos,
        "crates/core_pkg/src/workdir/child.rs",
        "fn f() {\n    let _ = dir_secret(1);\n}\n",
    );

    // pub(crate) 不报：依赖方 `app_pkg` 看不到 `core_pkg` 的 `pub(crate) crate_only`。
    write_and_publish(
        &lab,
        &crate_neg,
        "crates/app_pkg/src/use_crate_only.rs",
        "fn f() {\n    let _ = core_pkg::crate_only(1);\n}\n",
    );
    // pub(crate) 该报：同包 `core_pkg/src/same.rs` 看得到 `crate_only`。
    let c_crate_pos = write_and_publish(
        &lab,
        &crate_pos,
        "crates/core_pkg/src/same.rs",
        "fn f() {\n    let _ = crate::crate_only(1);\n}\n",
    );

    // pub 不报：不依赖 `core_pkg` 的独立包 `other_pkg` 看不到 `public_api`。
    write_and_publish(
        &lab,
        &pub_neg,
        "crates/other_pkg/src/use_pub.rs",
        "fn f() {\n    let _ = public_api(1);\n}\n",
    );
    // pub 该报：依赖 `core_pkg` 的 `app_pkg` 看得到 `core_pkg::public_api`。
    let c_pub_pos = write_and_publish(
        &lab,
        &pub_pos,
        "crates/app_pkg/src/use_pub.rs",
        "fn f() {\n    let _ = core_pkg::public_api(1);\n}\n",
    );

    lab.check();
    let hits = lab.active();
    let got: Vec<(&str, &str)> = hits
        .iter()
        .map(|h| (h["change"].as_str().unwrap(), h["key"].as_str().unwrap()))
        .collect();
    assert_eq!(hits.len(), 4, "应只命中 4 个可见调用方：{got:?}");
    assert!(hits.iter().all(|h| h["other"] == c_chg.as_str()));
    assert!(got.contains(&(c_priv_pos.as_str(), "secret_step")));
    assert!(got.contains(&(c_mod_pos.as_str(), "dir_secret")));
    assert!(got.contains(&(c_crate_pos.as_str(), "crate_only")));
    assert!(got.contains(&(c_pub_pos.as_str(), "public_api")));
}

/// 规则 3：写成路径 `A::B` 时前缀 `A` 必须对上符号所属（类型名或模块名）；只写 `B` 按规则 1、2 算。
#[test]
fn rule3_qualified_path_prefix_positive_and_negative() {
    let lab = Lab::new("rule3-qualified-path");
    setup_multi_crate(&lab);

    let chg = lab.connect("chg");
    let neg_enum = lab.connect("neg-enum");
    let pos_enum = lab.connect("pos-enum");
    let neg_assoc = lab.connect("neg-assoc");
    let pos_assoc = lab.connect("pos-assoc");
    let neg_mod = lab.connect("neg-mod");
    let pos_mod = lab.connect("pos-mod");
    let pos_bare = lab.connect("pos-bare");

    // 删掉 `Carry::Skipped`，改 `Foo::build` 与 `alpha::mod_helper` 的签名（全部在同包 `core_pkg` 且 `pub`）。
    let c_chg = write_and_publish(
        &lab,
        &chg,
        "crates/core_pkg/src/alpha.rs",
        "fn secret_step(x: u32) -> u32 { x }\n\npub enum Carry {\n    Brought,\n}\n\npub struct Foo;\nimpl Foo {\n    pub fn build(x: u32, y: u32) -> u32 { x + y }\n}\n\npub fn mod_helper(x: u32, y: u32) -> u32 { x + y }\n",
    );

    // 不报：同包写的是另一个枚举前缀 `ChildOutcome::Skipped`（值表达式与模式匹配）。
    write_and_publish(
        &lab,
        &neg_enum,
        "crates/core_pkg/src/neg_enum.rs",
        "pub enum ChildOutcome {\n    Skipped,\n}\nfn f(o: ChildOutcome) -> ChildOutcome {\n    match o {\n        ChildOutcome::Skipped => ChildOutcome::Skipped,\n    }\n}\n",
    );
    // 该报：前缀正是 `Carry::Skipped`。
    let c_pos_enum = write_and_publish(
        &lab,
        &pos_enum,
        "crates/core_pkg/src/pos_enum.rs",
        "fn f() -> crate::alpha::Carry {\n    Carry::Skipped\n}\n",
    );

    // 不报：同包写的是另一个类型前缀 `Bar::build(1)`。
    write_and_publish(
        &lab,
        &neg_assoc,
        "crates/core_pkg/src/neg_assoc.rs",
        "fn f() {\n    let _ = Bar::build(1);\n}\n",
    );
    // 该报：前缀正是 `Foo::build(1)`。
    let c_pos_assoc = write_and_publish(
        &lab,
        &pos_assoc,
        "crates/core_pkg/src/pos_assoc.rs",
        "fn f() {\n    let _ = Foo::build(1);\n}\n",
    );

    // 不报：同包写的是另一个模块前缀 `other_mod::mod_helper(1)`。
    write_and_publish(
        &lab,
        &neg_mod,
        "crates/core_pkg/src/neg_mod.rs",
        "fn f() {\n    let _ = other_mod::mod_helper(1);\n}\n",
    );
    // 该报：前缀正是 `alpha::mod_helper(1)`。
    let c_pos_mod = write_and_publish(
        &lab,
        &pos_mod,
        "crates/core_pkg/src/pos_mod.rs",
        "fn f() {\n    let _ = alpha::mod_helper(1);\n}\n",
    );
    // 该报：只写 `mod_helper(1)` 无前缀，按规则 1、2 命中。
    let c_pos_bare = write_and_publish(
        &lab,
        &pos_bare,
        "crates/core_pkg/src/pos_bare.rs",
        "fn f() {\n    let _ = mod_helper(1);\n}\n",
    );

    lab.check();
    let hits = lab.active();
    let got: Vec<(&str, &str)> = hits
        .iter()
        .map(|h| (h["change"].as_str().unwrap(), h["key"].as_str().unwrap()))
        .collect();
    assert_eq!(hits.len(), 4, "应只命中前缀对得上或无前缀的 4 条：{got:?}");
    assert!(hits.iter().all(|h| h["other"] == c_chg.as_str()));
    assert!(got.contains(&(c_pos_enum.as_str(), "Skipped")));
    assert!(got.contains(&(c_pos_assoc.as_str(), "build")));
    assert!(got.contains(&(c_pos_mod.as_str(), "mod_helper")));
    assert!(got.contains(&(c_pos_bare.as_str(), "mod_helper")));
}
