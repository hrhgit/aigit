//! File declarations protect entire cache blocks and isolate declaration errors.

use crate::common::{self, Lab, make_tagged_cache};
use serde_json::json;
use std::fs;

#[test]
fn clean_reuses_only_identical_directory_rules_and_leaves_generated_files_to_du() {
    let lab = Lab::new("shared-declarations");
    let main = lab.repo();
    let same = lab.connect("same");
    let different = lab.connect("different");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit.generated", "other_ignored/report");
    for wt in [&main, &same, &different] {
        lab.write(wt, "target/out", "built");
        lab.write(wt, "other_ignored/report", "generated");
    }
    lab.write(&main, ".aigit/files/cache", "/target/\n");
    lab.write(&same, ".aigit/files/cache", "/target/\n");
    lab.write(&different, ".aigit/files/cache", "/build/\n");
    lab.write(&different, "build/out", "built");

    let trace = lab.root.join("trace");
    fs::create_dir(&trace).unwrap();
    let preview = lab.exec(
        common::disk_bin(),
        &main,
        &["clean", "-n", "--json"],
        &[
            ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(preview.code, 0, "{} {}", preview.out, preview.err);
    let kept = preview.json["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 3, "{}", preview.out);
    for path in [
        main.join("target"),
        same.join("target"),
        different.join("build"),
    ] {
        assert!(
            kept.iter().any(|row| row["path"] == json!(path)),
            "{}",
            preview.out
        );
    }
    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    let dirs = du.json["dirs"].as_array().unwrap();
    assert_eq!(dirs.len(), 3, "{}", du.out);
    for dir in dirs {
        assert_eq!(dir["generated"]["files"], 1, "{dir}");
    }
    let gits = common::collect_git_trace(&trace);
    assert!(!gits.is_empty(), "missing Git trace");
    let count = |name: &str| gits.iter().filter(|git| *git == name).count();
    assert!(count("ls-files") <= 3, "{gits:?}");
    assert!(count("init") <= 1, "{gits:?}");
    assert!(count("check-ignore") <= 2, "{gits:?}");
}

#[test]
fn declared_nested_cache_is_cleaned_but_private_file_keeps_entire_block() {
    let lab = Lab::new("declared-cache");
    let repo = lab.repo();
    lab.config_set("aigit-disk.idle", "1");
    lab.write(
        &repo,
        ".aigit/files/cache",
        "/other_ignored/nested/build/\n/target/\n",
    );
    lab.write(&repo, ".aigit/files/private", "*.key\n!example.key\n");
    lab.write(&repo, "other_ignored/nested/build/out", "generated");
    lab.write(&repo, "other_ignored/nested/keep", "keep");
    let cache = make_tagged_cache(&repo, "target", 20_000, 8192);
    lab.write(&repo, "target/example.key", "example");
    lab.write(&repo, "target/debug/local.key", "private");
    common::set_tree_age(&repo.join("other_ignored"), 20_000);

    let preview = lab.disk(&["clean", "-n", "--json"]);
    let kept = &preview.json["kept"][0];
    assert_eq!(kept["why"], "declared", "{}", preview.out);
    assert_eq!(kept["reason"], "private", "{}", preview.out);
    assert_eq!(kept["private_example"], "target/debug/local.key");
    assert_eq!(preview.json["cleaned"].as_array().unwrap().len(), 1);
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.json["kept"][0]["reason"], "private", "{}", clean.out);
    assert!(!repo.join("other_ignored/nested/build").exists());
    assert!(repo.join("other_ignored/nested/keep").exists());
    assert!(cache.join("debug/artifact.bin").exists());

    let now = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(now.json["kept"][0]["reason"], "private", "{}", now.out);
    assert!(cache.join("debug/local.key").exists());
}

#[test]
fn first_private_path_and_full_size_agree_in_preview_report_and_cleanup() {
    let lab = Lab::new("private-order");
    let wt = lab.repo();
    lab.config_set("aigit-disk.maxProjectSize", "4G");
    lab.write(&wt, ".aigit/files/private", "*.key\n!example.key\n");
    let cache = make_tagged_cache(&wt, "target", 0, 8193);
    lab.write(&wt, "target/example.key", "example");
    lab.write(&wt, "target/z.key", "last in root");
    lab.write(&wt, "target/debug/a.key", "first by full path");
    lab.write(&wt, "target/y.key", "first in traversal");
    fs::hard_link(cache.join("debug/artifact.bin"), cache.join("copy")).unwrap();
    common::set_tree_age(&cache, 20_000);

    let du = lab.disk(&["du", "--json"]);
    let row = &du.json["dirs"][0]["caches"][0];
    assert_eq!(row["private_example"], "target/y.key", "{}", du.out);
    assert_eq!(row["files"], 7, "{}", du.out);
    let tree = aigit_disk::measure::measure_path_excluding(&cache, &[]);
    assert_eq!(row["bytes"], tree.bytes);
    for args in [["clean", "-n", "--json"], ["clean", "--now", "--json"]] {
        let out = lab.disk(&args);
        assert_eq!(&out.json["kept"][0], row, "{}", out.out);
    }
    let sweep = lab.sweep();
    assert_eq!(sweep.code, 0, "{}", sweep.err);
    assert!(cache.join("debug/a.key").is_file());
    assert_eq!(
        fs::read(cache.join("y.key")).unwrap(),
        b"first in traversal"
    );
}

#[test]
fn one_private_query_per_worktree_preserves_each_block_and_its_first_match() {
    let lab = Lab::new("private-groups");
    let main = lab.repo();
    let other = lab.connect("other");
    lab.config_set("aigit-disk.minFree", "0%");
    for wt in [&main, &other] {
        for block in ["build", "node_modules", "target"] {
            make_tagged_cache(wt, block, 20_000, 4096);
        }
        lab.write(wt, "target/z.key", "second");
        lab.write(wt, "target/a.key", "first");
        lab.write(wt, "node_modules/example.key", "example");
        lab.write(wt, "build/debug/item.key", "build");
    }
    lab.write(&main, ".aigit/files/private", "*.key\n!example.key\n");
    lab.write(&other, ".aigit/files/private", "node_modules/*.key\n");

    let trace = lab.root.join("trace");
    fs::create_dir(&trace).unwrap();
    let preview = lab.exec(
        common::disk_bin(),
        &main,
        &["clean", "-n", "--json"],
        &[
            ("AIGIT_EXE", lab.aigit.to_str().unwrap()),
            ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ],
        None,
    );
    assert_eq!(preview.code, 0, "{} {}", preview.out, preview.err);
    let kept = preview.json["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 6, "{}", preview.out);
    let expected = [
        (main.join("target"), "target/a.key"),
        (main.join("build"), "build/debug/item.key"),
        (other.join("node_modules"), "node_modules/example.key"),
    ];
    for (path, file) in &expected {
        let row = kept.iter().find(|r| r["path"] == json!(path)).unwrap();
        assert_eq!(row["reason"], "private", "{row}");
        assert_eq!(row["private_example"], *file, "{row}");
    }
    let clean = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(clean.json["cleaned"].as_array().unwrap().len(), 3);
    assert_eq!(clean.json["kept"].as_array().unwrap().len(), 3);
    for (path, _) in expected {
        assert!(path.is_dir());
    }
    assert!(!main.join("node_modules").exists());
    assert!(!other.join("target").exists());
    assert!(!other.join("build").exists());

    let commands = common::collect_git_trace(&trace);
    let calls = commands.iter().filter(|s| *s == "check-ignore").count();
    assert_eq!(calls, 2, "{commands:?}");
}

#[test]
fn unreadable_declaration_keeps_its_worktree_but_other_caches_are_cleaned() {
    let lab = Lab::new("bad-declaration");
    lab.config_set("aigit-disk.idle", "1");
    let wt = lab.connect("bad");
    fs::create_dir_all(wt.join(".aigit/files/private")).unwrap();
    lab.write(&wt, ".aigit/files/cache", "/build/\n");
    lab.write(&wt, "build/out", "declared only");
    let protected = make_tagged_cache(&wt, "target", 20_000, 4096);
    let cleanable = make_tagged_cache(&lab.repo(), "target", 20_000, 4096);
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.code, 0, "{} {}", clean.out, clean.err);
    assert_eq!(clean.json["failed"].as_array().unwrap().len(), 1);
    let kept = clean.json["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 2, "{}", clean.out);
    assert!(
        kept.iter()
            .all(|cache| cache["reason"] == "declaration_error")
    );
    assert!(kept.iter().any(|cache| cache["why"] == "declared"));
    assert!(protected.exists() && wt.join("build/out").exists());
    assert!(!cleanable.exists());
}

#[test]
fn prune_respects_private_files_inside_cache_and_cleans_declared_cache() {
    let lab = Lab::new("prune-declaration");
    let repo = lab.repo();
    lab.write(&repo, ".aigit/files/private", "*.key\n");
    lab.write(&repo, ".aigit/files/cache", "/target/\n");
    lab.git(&repo, &["add", ".aigit/files"]);
    lab.git(&repo, &["commit", "-qm", "declare cache and private files"]);
    // Use the same commit as trunk, so prune tests only the cache declaration.
    lab.git(&repo, &["update-ref", "refs/aigit/main", "HEAD"]);
    let add = |name: &str| {
        let path = lab.root.join(name);
        lab.git(
            &repo,
            &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
        );
        path
    };
    let keep = add("private");
    let remove = add("declared");
    lab.write(&keep, "target/local.key", "private");
    lab.write(&remove, "target/out", "generated");
    common::set_worktree_age(&keep, 20_000);
    common::set_worktree_age(&remove, 20_000);
    let out = lab.disk(&[
        "prune",
        "--expire",
        "1s",
        keep.to_str().unwrap(),
        remove.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let rows = out.json["dirs"].as_array().unwrap();
    let private = rows.iter().find(|dir| dir["reason"] == "private").unwrap();
    assert_eq!(private["ignored"], json!(["target/local.key"]));
    assert!(keep.join("target/local.key").is_file());
    assert!(rows.iter().any(|dir| dir["pruned"] == true), "{}", out.out);
    assert!(!remove.exists());
}

/// Go 测试先建出 `target/go`，Cargo 就不再写标记。本仓库靠随仓库提交的声明认出它。
#[test]
fn untagged_build_directory_of_this_repository_is_a_cache() {
    let lab = Lab::new("untagged-target");
    lab.config_set("aigit-disk.idle", "1");
    let wt = lab.connect("worker");
    lab.write(
        &wt,
        ".aigit/files/cache",
        include_str!("../../../.aigit/files/cache"),
    );
    lab.write(&wt, "target/debug/app", "built");
    lab.write(&wt, "target/go/aigit-card", "built");
    common::set_tree_age(&wt.join("target"), 20_000);
    let du = lab.disk(&["du", "--json"]);
    let worker = du.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|dir| dir["dir"] == json!(wt))
        .expect("worker in du");
    let cache = &worker["caches"][0];
    assert_eq!(cache["why"], "declared", "{}", du.out);
    let target = wt.join("target");
    let preview = lab.disk(&["clean", "-n", "--json"]);
    assert_eq!(preview.json["cleaned"][0]["path"], json!(target));
    assert_eq!(preview.json["cleaned"][0]["bytes"], cache["bytes"]);
    assert!(target.is_dir());
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(
        clean.json["cleaned"], preview.json["cleaned"],
        "{}",
        clean.out
    );
    assert!(!target.exists());
}

#[test]
fn keep_protects_cache_even_with_empty_subdirectory() {
    let lab = Lab::new("keep-cache");
    let repo = lab.repo();
    lab.config_add("aigit-keep.dir", "/target/notes/");
    lab.config_add("aigit-keep.dir", "/build/");
    let cache = make_tagged_cache(&repo, "target", 20_000, 8192);
    fs::create_dir(cache.join("notes")).unwrap();
    lab.write(
        &repo,
        ".aigit/files/cache",
        "/build/
",
    );
    lab.write(&repo, "build/item", "sample");
    let out = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert!(cache.join("notes").is_dir(), "{}", out.out);
    assert!(repo.join("build/item").is_file(), "{}", out.out);
}
