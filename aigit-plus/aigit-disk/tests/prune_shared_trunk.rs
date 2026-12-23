//! `aigit disk du` / `prune` 对合并提交侧边（第二父提交一侧）已进主干内容的识别。

mod common;

use aigit_plugin_kit::platform;
use common::{Lab, set_worktree_age};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn find_dir<'a>(json: &'a Value, suffix: &str) -> &'a Value {
    json["dirs"]
        .as_array()
        .expect("dirs array")
        .iter()
        .find(|d| d["dir"].as_str().is_some_and(|p| p.ends_with(suffix)))
        .unwrap_or_else(|| panic!("missing dir ending with {suffix} in {json}"))
}

fn commit_files_on(lab: &Lab, parent: &str, files: &[(&str, Option<&str>)], msg: &str) -> String {
    let repo = lab.repo();
    let scratch = lab.root.join("scratch-commit");
    let _ = fs::remove_dir_all(&scratch);
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            "-q",
            scratch.to_str().unwrap(),
            parent,
        ],
    );
    for (path, content) in files {
        let full = scratch.join(path);
        match content {
            Some(text) => lab.write(&scratch, path, text),
            None if full.exists() => fs::remove_file(&full).unwrap(),
            None => {}
        }
    }
    lab.git(&scratch, &["add", "-A"]);
    let tree = lab.git(&scratch, &["write-tree"]);
    lab.git(
        &repo,
        &["worktree", "remove", "--force", scratch.to_str().unwrap()],
    );
    lab.git(&repo, &["commit-tree", &tree, "-p", parent, "-m", msg])
}

fn advance_shared_merge(lab: &Lab, p1: &str, p2: &str, msg: &str) -> String {
    let repo = lab.repo();
    let merged = lab.git(&repo, &["merge-tree", "--write-tree", p1, p2]);
    let tree = merged.lines().next().unwrap().trim().to_string();
    let m = lab.git(
        &repo,
        &["commit-tree", &tree, "-p", p1, "-p", p2, "-m", msg],
    );
    let req = json!({"protocol": 2, "op": "advance", "commit": m, "shared": true}).to_string();
    let out = lab.run(&repo, &["request"], Some(&req));
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    assert_eq!(out.json["ok"], true, "{}", out.out);
    m
}

fn commit_in(lab: &Lab, wt: &Path, path: &str, content: &str, msg: &str) {
    lab.write(wt, path, content);
    lab.git(wt, &["add", path]);
    lab.git(wt, &["commit", "-qm", msg]);
}

fn advance_shared_commit(lab: &Lab, commit: &str) {
    let req = json!({"protocol": 2, "op": "advance", "commit": commit, "shared": true}).to_string();
    let adv = lab.run(&lab.repo(), &["request"], Some(&req));
    assert_eq!(adv.code, 0, "{} {}", adv.out, adv.err);
    assert_eq!(adv.json["ok"], true, "{}", adv.out);
}

fn setup_shared_merge_history(
    lab: &Lab,
    b0: &str,
) -> (
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let wt_side_overwritten = lab.connect("wt-side-overwritten");
    let wt_side_reverted = lab.connect("wt-side-reverted");
    let wt_side_merged = lab.connect("wt-side-merged");
    let wt_never = lab.connect("wt-never");

    // 1. 侧边链上先落 z.txt=v1、再落 z.txt=v2，随后经 M1(p1=P1, p2=L2) 合进主干；
    //    M1 上只有 v2，第一父线上从未出现过 v1。
    commit_in(lab, &wt_side_overwritten, "z.txt", "v1\n", "wt z v1");
    let l1 = commit_files_on(lab, b0, &[("z.txt", Some("v1\n"))], "side L1 z=v1");
    let l2 = commit_files_on(lab, &l1, &[("z.txt", Some("v2\n"))], "side L2 z=v2");
    let p1 = commit_files_on(lab, b0, &[("p1.txt", Some("p1\n"))], "first-parent P1");
    let m1 = advance_shared_merge(lab, &p1, &l2, "merge side z=v1->v2");

    // 2. 侧边链先落 y.txt=side-y，随后在合并前被退回删除；M2(p1=P2, p2=R_y) 在 y.txt 上与
    //    p1 完全同树（TREESAME），缺少 --full-history 会把整条侧边剪掉。
    commit_in(lab, &wt_side_reverted, "y.txt", "side-y\n", "wt y side");
    let ly = commit_files_on(lab, &m1, &[("y.txt", Some("side-y\n"))], "side Ly");
    let ry = commit_files_on(lab, &ly, &[("y.txt", None)], "side yield Ry");
    let p2 = commit_files_on(lab, &m1, &[("p2.txt", Some("p2\n"))], "first-parent P2");
    let m2 = advance_shared_merge(lab, &p2, &ry, "merge side y reverted");

    // 3. 侧边改 shared.txt 第 1 行，第一父改第 10 行，M3 合入两者，随后 P4 再改第 1 行；
    //    merge-tree 与 P4 冲突，只能靠第 5 步在侧边历史里找到 L_shared 的 blob。
    let side_shared = "L1-side\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n";
    commit_in(
        lab,
        &wt_side_merged,
        "shared.txt",
        side_shared,
        "wt shared line 1",
    );
    let l_shared = commit_files_on(
        lab,
        &m2,
        &[("shared.txt", Some(side_shared))],
        "side shared",
    );
    let p3 = commit_files_on(
        lab,
        &m2,
        &[(
            "shared.txt",
            Some("l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nL10-peer\n"),
        )],
        "first-parent shared line 10",
    );
    let m3 = advance_shared_merge(lab, &p3, &l_shared, "merge shared lines");
    let p4 = commit_files_on(
        lab,
        &m3,
        &[(
            "shared.txt",
            Some("L1-later\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nL10-peer\n"),
        )],
        "later overwrite line 1",
    );
    advance_shared_commit(lab, &p4);

    // 4. 对照：从未进过主干（无论第一父还是侧边）的本地改动仍必须保护。
    commit_in(lab, &wt_never, "z.txt", "never-in-trunk\n", "wt never");
    (
        wt_side_overwritten,
        wt_side_reverted,
        wt_side_merged,
        wt_never,
    )
}

#[test]
fn du_and_prune_recognize_side_branch_content_in_shared_trunk_merges() {
    if common::process_table_is_incomplete() {
        return;
    }
    let lab = Lab::new("disk-side-trunk");
    lab.config_set("aigit.follow", "false");

    let wt_driver = lab.connect("wt-driver");
    commit_in(
        &lab,
        &wt_driver,
        "shared.txt",
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
        "seed shared",
    );
    assert_eq!(lab.aigit(&wt_driver, &["land"])["ok"], true);
    lab.settle();
    let b0 = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);

    let (wt_side_overwritten, wt_side_reverted, wt_side_merged, wt_never) =
        setup_shared_merge_history(&lab, &b0);

    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    for name in ["wt-side-overwritten", "wt-side-reverted", "wt-side-merged"] {
        assert_eq!(
            find_dir(&du.json, name)["in_trunk"],
            true,
            "{name}: {}",
            du.out
        );
    }
    assert_eq!(
        find_dir(&du.json, "wt-never")["in_trunk"],
        false,
        "{}",
        du.out
    );

    let expire = if platform::complete_process_table().is_ok() {
        "now"
    } else {
        for wt in [&wt_side_overwritten, &wt_side_reverted, &wt_side_merged] {
            set_worktree_age(wt, 7_200);
        }
        "1h"
    };
    let pruned = lab.disk(&[
        "prune",
        "--expire",
        expire,
        wt_side_overwritten.to_str().unwrap(),
        wt_side_reverted.to_str().unwrap(),
        wt_side_merged.to_str().unwrap(),
        wt_never.to_str().unwrap(),
        "--json",
    ]);
    assert_eq!(pruned.code, 0, "{} {}", pruned.out, pruned.err);
    for (name, dir) in [
        ("wt-side-overwritten", &wt_side_overwritten),
        ("wt-side-reverted", &wt_side_reverted),
        ("wt-side-merged", &wt_side_merged),
    ] {
        assert_eq!(
            find_dir(&pruned.json, name)["pruned"],
            true,
            "{name}: {}",
            pruned.out
        );
        assert!(!dir.exists(), "{name} should be removed");
    }
    assert_eq!(find_dir(&pruned.json, "wt-never")["pruned"], false);
    assert_eq!(find_dir(&pruned.json, "wt-never")["reason"], "not_in_trunk");
    assert!(wt_never.is_dir());
}
