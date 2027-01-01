//! File declarations protect entire cache blocks and isolate declaration errors.

use crate::common::{self, Lab, make_tagged_cache};
use serde_json::json;
use std::fs;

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
