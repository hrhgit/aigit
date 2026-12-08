//! 名字和签名检查的符号消歧：区分方法调用与自由函数、按语言家族与 Rust crate 路径/Cargo 依赖边界分清定义，
//! 防止标准库方法（如 `std::fs::File::try_lock()`）撞上其他 crate 里的自定义自由函数 `try_lock`。

mod common;
use common::Lab;
use std::path::Path;

/// 在仓库里建一个多 crate Cargo 工作区：
/// - `crates/aigit-core`：定义 `pub fn public_lock()` 与私有 `fn internal_lock()`
/// - `crates/other-dep`：独立依赖包
/// - `crates/aigit`：依赖 `aigit-core` 与 `other-dep`（不依赖 `aigit-readfs`）
/// - `aigit-plus/aigit-readfs`：独立包，定义 `pub fn try_lock(path: &str)`
fn setup_workspace(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/aigit-core\", \"crates/other-dep\", \"crates/aigit\", \"aigit-plus/aigit-readfs\"]\n",
    );
    lab.write(
        &r,
        "crates/aigit-core/Cargo.toml",
        "[package]\nname = \"aigit-core\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "crates/aigit-core/src/lib.rs",
        "pub fn public_lock() -> bool { true }\nfn internal_lock() -> bool { true }\n",
    );
    lab.write(
        &r,
        "crates/other-dep/Cargo.toml",
        "[package]\nname = \"other-dep\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "crates/other-dep/src/lib.rs",
        "pub fn other_marker() {}\n",
    );
    lab.write(
        &r,
        "crates/aigit/Cargo.toml",
        "[package]\nname = \"aigit\"\nversion = \"0.1.0\"\n[dependencies]\naigit-core = { path = \"../aigit-core\" }\nother-dep = { path = \"../other-dep\" }\n",
    );
    lab.write(&r, "crates/aigit/src/main.rs", "fn main() {}\n");
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/Cargo.toml",
        "[package]\nname = \"aigit-readfs\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "aigit-plus/aigit-readfs/src/slots.rs",
        "pub fn try_lock(path: &str) -> bool { !path.is_empty() }\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "workspace"]);
    lab.aigit(&r, &["status"]);
}

fn write_and_publish(lab: &Lab, wt: &Path, path: &str, body: &str) -> String {
    lab.write(wt, path, body);
    lab.publish(wt)
}

#[test]
fn stdlib_file_try_lock_method_never_collides_with_other_crate_free_fn() {
    let lab = Lab::new("disambig-golden-try-lock");
    setup_workspace(&lab);
    let readfs = lab.connect("readfs");
    let golden = lab.connect("golden");

    // 精确复现 golden 任务误报：readfs 把 `pub fn try_lock` 改成私有，golden 在 `crates/aigit` 调 `f.try_lock()`。
    write_and_publish(
        &lab,
        &readfs,
        "aigit-plus/aigit-readfs/src/slots.rs",
        "fn try_lock(path: &str) -> bool { !path.is_empty() }\n",
    );
    write_and_publish(
        &lab,
        &golden,
        "crates/aigit/tests/queue_golden.rs",
        "fn probe(f: &std::fs::File) -> bool {\n    f.try_lock().is_ok()\n}\n",
    );

    lab.check();
    assert!(
        lab.active().is_empty(),
        "跨 crate 的方法调用 f.try_lock() 不应撞上 readfs 自由函数 try_lock：{}",
        lab.status()
    );

    // readfs 先落地后仍不得误报。
    lab.land(&readfs);
    lab.check();
    assert!(
        lab.active().is_empty(),
        "readfs 落地后仍不应误报：{}",
        lab.status()
    );

    // 反向场景：readfs 改名删掉 `try_lock`，golden 在另一 crate 写 `f.try_lock()` 或 `std::fs::File::try_lock(f)` 也不误报。
    let del = lab.connect("del-readfs");
    write_and_publish(
        &lab,
        &del,
        "aigit-plus/aigit-readfs/src/slots.rs",
        "fn try_lock_v2(path: &str) -> bool { !path.is_empty() }\n",
    );
    lab.check();
    assert!(
        lab.active().is_empty(),
        "删除其他 crate 私有函数不应撞上方法调用：{}",
        lab.status()
    );
}

#[test]
fn same_crate_method_and_stdlib_ufcs_ignored_while_free_call_is_caught() {
    let lab = Lab::new("disambig-same-crate");
    setup_workspace(&lab);
    let a = lab.connect("a");
    let b = lab.connect("b");
    let c = lab.connect("c");

    // A 修改同 crate 内 `try_lock` 的签名。
    let ca = write_and_publish(
        &lab,
        &a,
        "aigit-plus/aigit-readfs/src/slots.rs",
        "pub fn try_lock(path: &str, wait: bool) -> bool { !path.is_empty() && wait }\n",
    );
    // B 在同 crate 内只写了标准库方法 `f.try_lock()` 和 UFCS `std::fs::File::try_lock(f)`：不得误报。
    write_and_publish(
        &lab,
        &b,
        "aigit-plus/aigit-readfs/src/only_std.rs",
        "fn check(f: &std::fs::File) -> bool {\n    let _ = f.try_lock();\n    std::fs::File::try_lock(f).is_ok()\n}\n",
    );
    // C 在同 crate 内同时写了方法调用 `f.try_lock()` 和真实的自由函数调用 `crate::slots::try_lock("x")`：必须抓住第 3 行。
    let cc = write_and_publish(
        &lab,
        &c,
        "aigit-plus/aigit-readfs/src/mixed.rs",
        "fn check(f: &std::fs::File) -> bool {\n    let _ = f.try_lock();\n    crate::slots::try_lock(\"x\")\n}\n",
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "只应命中真实自由函数调用 C：{hits:?}");
    assert_eq!(hits[0]["kind"], "signature");
    assert_eq!(hits[0]["key"], "try_lock");
    assert_eq!(hits[0]["change"], cc.as_str());
    assert_eq!(hits[0]["other"], ca.as_str());
    assert_eq!(
        hits[0]["at"]["file"],
        "aigit-plus/aigit-readfs/src/mixed.rs"
    );
    assert_eq!(hits[0]["at"]["line"], 3);
}

#[test]
fn crate_path_and_visibility_distinguish_cross_crate_calls() {
    let lab = Lab::new("disambig-crate-path");
    setup_workspace(&lab);
    let a = lab.connect("a");
    let b_wrong_crate = lab.connect("b-wrong");
    let c_right_crate = lab.connect("c-right");
    let d_private = lab.connect("d-priv");

    // A 在 `aigit-core` 里把 `pub fn public_lock` 改成私有，并删掉私有函数 `internal_lock`。
    let ca = write_and_publish(
        &lab,
        &a,
        "crates/aigit-core/src/lib.rs",
        "fn public_lock() -> bool { true }\n",
    );
    // B 在 `crates/aigit` 显式调用另一个工作区 crate `other_dep::public_lock()`：路径明显指别的 crate，不报。
    write_and_publish(
        &lab,
        &b_wrong_crate,
        "crates/aigit/src/wrong.rs",
        "fn run() -> bool {\n    other_dep::public_lock()\n}\n",
    );
    // C 在 `crates/aigit` 调用 `aigit_core::public_lock()`：`aigit` 依赖 `aigit-core` 且原签名为 `pub`，必须报！
    let cc = write_and_publish(
        &lab,
        &c_right_crate,
        "crates/aigit/src/right.rs",
        "fn run() -> bool {\n    aigit_core::public_lock()\n}\n",
    );
    // D 在 `crates/aigit` 调用 `internal_lock()`：被删的 `internal_lock` 在 `aigit-core` 里本来就是私有的，跨 crate 不报。
    write_and_publish(
        &lab,
        &d_private,
        "crates/aigit/src/priv_use.rs",
        "fn run() -> bool {\n    internal_lock()\n}\n",
    );

    lab.check();
    let hits = lab.active();
    assert_eq!(hits.len(), 1, "只应命中跨 crate 调用 pub 项的 C：{hits:?}");
    assert_eq!(hits[0]["kind"], "signature");
    assert_eq!(hits[0]["key"], "public_lock");
    assert_eq!(hits[0]["change"], cc.as_str());
    assert_eq!(hits[0]["other"], ca.as_str());
    assert_eq!(hits[0]["at"]["file"], "crates/aigit/src/right.rs");
}
