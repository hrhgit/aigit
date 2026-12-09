//! 按需建图、`Trees::get_from` 就近增量更新与 `PackageMap` 按 `Cargo.toml` 内容缓存的集成测试。

mod common;
use aigit_crosscheck::aigit::OpenChange;
use aigit_crosscheck::check;
use aigit_crosscheck::code::Trees;
use aigit_crosscheck::diff;
use aigit_crosscheck::git::Repo;
use aigit_crosscheck::pkgmap;
use aigit_crosscheck::resolve::PackageMap;
use aigit_graph::{Graph, diff_signatures};
use common::{Lab, MAIN};
use std::fs;

fn setup_two_crates(lab: &Lab) {
    let r = lab.repo();
    lab.write(
        &r,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/a\", \"crates/b\"]\n",
    );
    lab.write(
        &r,
        "crates/a/Cargo.toml",
        "[package]\nname = \"crate-a\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "crates/a/src/lib.rs",
        "pub fn alpha_api() -> i32 { 1 }\n",
    );
    lab.write(
        &r,
        "crates/b/Cargo.toml",
        "[package]\nname = \"crate-b\"\nversion = \"0.1.0\"\n",
    );
    lab.write(
        &r,
        "crates/b/src/lib.rs",
        "pub fn beta_api() -> i32 { 2 }\n",
    );
    lab.git(&r, &["add", "-A"]);
    lab.git(&r, &["commit", "-q", "-m", "two crates"]);
    lab.aigit(&r, &["status"]);
}

#[test]
fn pkgmap_caches_by_cargo_toml_blob_and_invalidates_on_change() {
    let lab = Lab::new("pkgmap-cache");
    setup_two_crates(&lab);

    let repo = Repo::discover(&lab.repo()).unwrap();
    let main1 = repo.main_commit().unwrap().unwrap();
    let g1 = Graph::build(&repo.graph_repo(), &main1).unwrap();
    let cache = pkgmap::cache_path(&repo);
    assert!(!cache.exists(), "未建 PackageMap 前不应有缓存文件");

    let pm1 = PackageMap::build(&repo, &main1, &g1);
    assert!(cache.exists(), "首次构建后应落盘 pkgmap.json");
    assert!(!pm1.pkg_reaches("crates/b", "crates/a"));

    // 破坏缓存内容后再次构建：自动降级重建并覆盖坏缓存，不报错。
    fs::write(&cache, "{corrupt json").unwrap();
    let pm_recovered = PackageMap::build(&repo, &main1, &g1);
    assert!(!pm_recovered.pkg_reaches("crates/b", "crates/a"));
    let cache_text = fs::read_to_string(&cache).unwrap();
    assert!(cache_text.contains("crates/a/Cargo.toml"), "{cache_text}");

    // 再次用相同 Cargo.toml 构建应命中磁盘缓存：往缓存里验证 manifests 含旧 blob。
    let before_json: serde_json::Value = serde_json::from_str(&cache_text).unwrap();

    // 修改 crates/b/Cargo.toml 增加对 crate-a 的依赖并落到主干：blob 变化必须使缓存失效。
    let w = lab.connect("add-dep");
    lab.write(
        &w,
        "crates/b/Cargo.toml",
        "[package]\nname = \"crate-b\"\nversion = \"0.1.0\"\n[dependencies]\ncrate-a = { path = \"../a\" }\n",
    );
    lab.publish(&w);
    let main2 = lab.land(&w);

    let g2 = Graph::build(&repo.graph_repo(), &main2).unwrap();
    let pm2 = PackageMap::build(&repo, &main2, &g2);
    assert!(
        pm2.pkg_reaches("crates/b", "crates/a"),
        "Cargo.toml 改动后缓存必须失效并反映新依赖"
    );
    let after_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    assert_ne!(before_json["manifests"], after_json["manifests"]);
}

#[test]
fn lazy_check_skips_pkgmap_when_no_candidates_and_builds_on_demand() {
    let lab = Lab::new("lazy-pkgmap");
    setup_two_crates(&lab);

    let repo = Repo::discover(&lab.repo()).unwrap();
    let cache = pkgmap::cache_path(&repo);

    // 两个无冲突候选的滞后改动（仅文档与注释）：不应触发 PackageMap 构建。
    let a = lab.connect("doc-only");
    let b = lab.connect("comment-only");
    lab.write(&a, "docs/note.md", "plain documentation update\n");
    lab.publish(&a);
    lab.write(
        &b,
        "crates/b/src/lib.rs",
        "pub fn beta_api() -> i32 { 2 }\n// harmless comment\n",
    );
    lab.publish(&b);

    // 主干推进一次使 a、b 的 origin 均落后于主干。
    let m = lab.connect("adv");
    lab.write(&m, "crates/a/src/extra.rs", "pub fn adv_fn() {}\n");
    lab.publish(&m);
    lab.land(&m);

    lab.check();
    assert!(lab.active().is_empty(), "{}", lab.status());
    assert!(
        !cache.exists(),
        "无名字/签名候选时不应急切构建 PackageMap 或写入缓存"
    );

    // 引入一个真实签名变化与调用候选：按需构建 PackageMap 并正确消歧（b 未依赖 a，不误报）。
    let c = lab.connect("sig-change");
    lab.write(
        &c,
        "crates/a/src/lib.rs",
        "pub fn alpha_api(x: i32) -> i32 { x }\n",
    );
    lab.publish(&c);
    lab.write(
        &b,
        "crates/b/src/lib.rs",
        "pub fn beta_api() -> i32 { alpha_api() }\n",
    );
    lab.publish(&b);

    lab.check();
    assert!(cache.exists(), "出现签名候选时应按需构建并缓存 PackageMap");
    assert!(
        lab.active().is_empty(),
        "crate-b 未依赖 crate-a，跨 crate 消歧不应误报：{}",
        lab.status()
    );
}

#[test]
fn trees_get_from_matches_fresh_graph_build_across_diverged_commits() {
    let lab = Lab::new("trees-get-from");
    let w = lab.connect("diverged");
    let base = lab.git(&lab.repo(), &["rev-parse", MAIN]);

    // 主干前进两步，修改多个文件。
    let m = lab.connect("main-adv");
    lab.write(
        &m,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me(x: i32) { let _ = x; }\n",
    );
    lab.write(&m, "src/added_on_main.rs", "pub fn from_main() {}\n");
    lab.publish(&m);
    let main = lab.land(&m);

    // 滞后工作目录在旧 base 上修改 1 个文件。
    lab.write(&w, "src/feature.rs", "pub fn feat_fn() { keep_me(); }\n");
    lab.publish(&w);
    let st = lab.aigit(&w, &["status"]);
    let tip = st["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let repo = Repo::discover(&lab.repo()).unwrap();
    let mut trees = Trees::new(&repo, &main).unwrap();
    let base_g = trees.get(&base).unwrap();
    let tip_from_base = trees.get_from(&tip, &base).unwrap();
    let fresh_tip = Graph::build(&repo.graph_repo(), &tip).unwrap();

    assert_eq!(tip_from_base.files.len(), fresh_tip.files.len());
    assert_eq!(
        tip_from_base.defs_of("feat_fn"),
        fresh_tip.defs_of("feat_fn")
    );
    assert_eq!(
        tip_from_base.refs_of("keep_me"),
        fresh_tip.refs_of("keep_me")
    );
    assert_eq!(
        diff_signatures(&base_g, &tip_from_base),
        diff_signatures(&base_g, &fresh_tip)
    );
}

#[test]
fn lazy_check_catches_all_hits_when_origin_base_main_all_differ() {
    let lab = Lab::new("lazy-diverged-hits");
    // 在初始主干加一个非图文件（.txt）和一个签名函数。
    let init = lab.connect("setup");
    lab.write(&init, "notes/tokens.txt", "legacy_token\nkeep_token\n");
    lab.write(
        &init,
        "src/api.rs",
        "pub fn stable_api() -> i32 { 1 }\npub fn vanish_api() {}\n",
    );
    lab.publish(&init);
    lab.land(&init);

    // 三个并行改动都从这个 origin 开出：
    // 1) u_use：新写调用 vanish_api() 和按旧签名调用 stable_api()
    // 2) u_del_txt：只改非图文件 notes/tokens.txt 删掉 legacy_token
    // 3) m_step1 / m_step2：主干先后推进（删 vanish_api、改 stable_api 签名、在主干新增对 legacy_token 的使用）
    let u_use = lab.connect("u-use");
    lab.write(
        &u_use,
        "src/caller.rs",
        "pub fn call_both() -> i32 { vanish_api(); stable_api() }\n",
    );
    let c_use = lab.publish(&u_use);

    let u_del_txt = lab.connect("u-del-txt");
    lab.write(&u_del_txt, "notes/tokens.txt", "keep_token\n");
    let c_del_txt = lab.publish(&u_del_txt);

    // 主干第 1 步：删 vanish_api 并改 stable_api 签名。
    let m1 = lab.connect("m1");
    lab.write(
        &m1,
        "src/api.rs",
        "pub fn stable_api(v: i32) -> i32 { v }\n",
    );
    let cm1 = lab.publish(&m1);
    lab.land(&m1);

    // 让 u_del_txt 跟上主干第 1 步，使 origin != base；随后主干再走第 2 步使 origin != base != main。
    lab.aigit(&u_del_txt, &["sync"]);
    lab.write(&u_del_txt, "notes/tokens.txt", "keep_token\nmore_token\n");
    lab.publish(&u_del_txt);

    // 主干第 2 步：在另一个非图文件里新写了 legacy_token。
    let m2 = lab.connect("m2");
    lab.write(&m2, "notes/ref.txt", "uses legacy_token here\n");
    let cm2 = lab.publish(&m2);
    lab.land(&m2);

    lab.check();
    let hits = lab.active();
    assert_eq!(
        hits.len(),
        3,
        "应命中删名、改签名、非图文件主干在用 3 条：{hits:?}"
    );

    assert!(
        hits.iter().any(|h| h["kind"] == "name"
            && h["key"] == "vanish_api"
            && h["change"] == c_use.as_str()
            && h["other"] == cm1.as_str()
            && h["other_landed"] == true),
        "缺主干删名命中：{hits:?}"
    );
    assert!(
        hits.iter().any(|h| h["kind"] == "signature"
            && h["key"] == "stable_api"
            && h["change"] == c_use.as_str()
            && h["other"] == cm1.as_str()
            && h["other_landed"] == true),
        "缺主干改签名命中：{hits:?}"
    );
    assert!(
        hits.iter().any(|h| h["kind"] == "name"
            && h["key"] == "legacy_token"
            && h["change"] == c_del_txt.as_str()
            && h["other"] == cm2.as_str()
            && h["deletes"] == true
            && h["other_landed"] == true),
        "缺非图文件 main_uses 命中：{hits:?}"
    );
}

#[test]
fn name_hits_skips_origin_and_non_graph_builds_when_unused() {
    let lab = Lab::new("lazy-graph-count");
    let c0 = lab.git(&lab.repo(), &["rev-parse", MAIN]);

    // 改动 1：从 c0 开出，只改非图文件 notes.md（无删行）。
    let w_doc = lab.connect("doc");
    lab.write(&w_doc, "notes.md", "hello\nworld\n");
    let id_doc = lab.publish(&w_doc);
    let tip_doc = lab.aigit(&w_doc, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    // 推进主干到 c1。
    let m = lab.connect("adv");
    lab.write(&m, "src/extra.rs", "pub fn main_fn() {}\n");
    lab.publish(&m);
    let c1 = lab.land(&m);

    // 改动 2：已跟上主干 c1（origin == c0），只给 src/lib.rs 追加注释（uses 为空、无删行）。
    let w_rs = lab.connect("rs-comment");
    lab.write(
        &w_rs,
        "src/lib.rs",
        "pub fn old_helper() {}\npub fn keep_me() {}\n// comment\n",
    );
    let id_rs = lab.publish(&w_rs);
    let tip_rs = lab.aigit(&w_rs, &["status"])["status"]["version"]["commit"]
        .as_str()
        .unwrap()
        .to_string();

    let repo = Repo::discover(&lab.repo()).unwrap();

    // 仅非图文件改动且无命中：只建主干 1 张图，不建 base/tip/origin。
    let mut trees = Trees::new(&repo, &c1).unwrap();
    let chg_doc = OpenChange {
        id: id_doc,
        title: "doc".into(),
        commit: tip_doc.clone(),
        base: c0.clone(),
        origin: c0.clone(),
        created: 1,
        dir: Err("dir_unknown"),
        dir_path: None,
    };
    let d_doc = diff::parse(&repo.diff(&c0, &tip_doc).unwrap());
    let hits = check::name_hits(&repo, &c1, &mut trees, &[chg_doc], &[d_doc]).unwrap();
    assert!(hits.is_empty());
    assert_eq!(
        trees.built_count(),
        1,
        "纯非图文件改动无候选时只应建主干 1 张图"
    );

    // 已跟上主干（base == main）但 origin != main，且 uses 为空：只建 main + tip，不建 origin 图。
    let mut trees2 = Trees::new(&repo, &c1).unwrap();
    let chg_rs = OpenChange {
        id: id_rs,
        title: "rs".into(),
        commit: tip_rs.clone(),
        base: c1.clone(),
        origin: c0.clone(),
        created: 2,
        dir: Err("dir_unknown"),
        dir_path: None,
    };
    let d_rs = diff::parse(&repo.diff(&c1, &tip_rs).unwrap());
    let hits2 = check::name_hits(&repo, &c1, &mut trees2, &[chg_rs], &[d_rs]).unwrap();
    assert!(hits2.is_empty());
    assert_eq!(
        trees2.built_count(),
        2,
        "base == main 且 uses 为空时只建 main + tip，不应构建 origin 图"
    );
}

#[test]
fn in_process_check_run_uses_built_aigit_even_without_aigit_on_path() {
    let lab = Lab::new("inproc-aigit-exe");
    let w = lab.connect("caller");
    lab.write(&w, "src/lib.rs", "pub fn keep_me() {}\n");
    lab.publish(&w);

    let repo = Repo::discover(&lab.repo()).unwrap();
    let report = check::run(&repo).expect("进程内 check::run 必须用本次编出的 aigit");
    assert_eq!(
        report.changes, 1,
        "应经本次编出的 aigit 查到 1 个在途改动：{report:?}"
    );
    assert_eq!(
        aigit_plugin_kit::aigit::exe(),
        lab.aigit.as_os_str(),
        "进程内 aigit::exe() 必须指向本次编出的 aigit"
    );
}
