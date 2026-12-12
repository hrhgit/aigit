//! Integration tests for `aigit status` unpublished commit hints,
//! reverted-landing body/recovery display (single- and multi-paragraph),
//! and `aigit show` reverted commit details.
mod common;

use common::{Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn work_json_path(lab: &Lab, dir: &std::path::Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-work.json")
}

#[test]
fn unpublished_commits_reported_in_status_text_and_json_then_clears_after_land() {
    let lab = Lab::new("status-unpub-commits");
    let w = lab.connect("w1");
    let wf = work_json_path(&lab, &w);

    // Clean freshly connected directory: 0 unpublished, says "没有进行中的改动".
    let clean = lab.ok(&w, &["status", "--no-plugins"]);
    assert_eq!(clean["unpublished"], json!({"commits": 0, "files": 0}));
    let clean_text = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        clean_text.contains("这个目录没有进行中的改动。"),
        "{clean_text}"
    );
    assert!(!clean_text.contains("还没发布"), "{clean_text}");

    // Empty commit has no tree diff vs base: still clean.
    let w_empty = lab.connect("w-empty");
    lab.git(&w_empty, &["commit", "-q", "--allow-empty", "-m", "empty"]);
    let empty_st = lab.ok(&w_empty, &["status", "--no-plugins"]);
    assert_eq!(empty_st["unpublished"], json!({"commits": 0, "files": 0}));
    assert!(
        lab.text(&w_empty, &["status", "--no-plugins"])
            .contains("这个目录没有进行中的改动。")
    );

    // 1 local commit without `aigit publish` or `aigit land`.
    lab.write(&w, "m1-file.txt", "hello from m1\n");
    lab.git(&w, &["add", "m1-file.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "add m1-file"]);

    let before_wf = fs::read(&wf).unwrap();
    let st1 = lab.ok(&w, &["status", "--no-plugins"]);
    assert!(st1["status"].is_null(), "{st1}");
    assert_eq!(
        st1["unpublished"],
        json!({"commits": 1, "files": 1}),
        "{st1}"
    );
    assert_eq!(
        fs::read(&wf).unwrap(),
        before_wf,
        "status must stay read-only"
    );

    let text1 = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        !text1.contains("没有进行中的改动"),
        "must not claim no ongoing changes:\n{text1}"
    );
    assert!(
        text1.contains("这个目录有 1 个提交还没发布（改了 1 个文件）。")
            && text1.contains("aigit land")
            && text1.contains("aigit publish"),
        "unexpected text1:\n{text1}"
    );

    // Under gix, reporting unpublished commits starts 0 external git processes.
    if std::env::var_os("AIGIT_NO_LIB").is_none() {
        let trace = lab.root.join("trace-unpub");
        fs::create_dir_all(&trace).unwrap();
        let traced = lab.run(
            &w,
            &["status", "--no-plugins"],
            &[
                ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
                ("AIGIT_NO_RUNNER", "1"),
            ],
            None,
        );
        assert_eq!(traced.code, 0, "{} {}", traced.out, traced.err);
        let mut started = String::new();
        for entry in fs::read_dir(&trace).unwrap() {
            started += &fs::read_to_string(entry.unwrap().path()).unwrap();
        }
        assert!(
            started.is_empty(),
            "status with unpublished commits must start 0 git processes under gix: {started}"
        );
    }

    // Second unpublished commit touching a second file.
    lab.set_line(&w, "f.txt", 2, "two-edited");
    lab.git(&w, &["add", "f.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "edit f.txt"]);
    let st2 = lab.ok(&w, &["status", "--no-plugins"]);
    assert_eq!(
        st2["unpublished"],
        json!({"commits": 2, "files": 2}),
        "{st2}"
    );
    let text2 = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        text2.contains("这个目录有 2 个提交还没发布（改了 2 个文件）。"),
        "{text2}"
    );

    // After `aigit publish`, unpublished count drops to 0.
    lab.ok(&w, &["publish"]);
    let after_pub = lab.ok(&w, &["status", "--no-plugins"]);
    assert!(after_pub["status"].is_object(), "{after_pub}");
    assert_eq!(
        after_pub["unpublished"],
        json!({"commits": 0, "files": 0}),
        "{after_pub}"
    );
    let after_pub_text = lab.text(&w, &["status", "--no-plugins"]);
    assert!(!after_pub_text.contains("还没发布"), "{after_pub_text}");

    // Another commit AFTER latest published version is reported clearly.
    lab.write(&w, "extra.txt", "more\n");
    lab.git(&w, &["add", "extra.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "add extra"]);
    let st3 = lab.ok(&w, &["status", "--no-plugins"]);
    assert_eq!(
        st3["unpublished"],
        json!({"commits": 1, "files": 1}),
        "{st3}"
    );
    let text3 = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        text3.contains("最新版本之后还有 1 个提交还没发布（改了 1 个文件）。")
            && text3.contains("aigit land"),
        "{text3}"
    );

    // After `aigit land`, status returns to clean "没有进行中的改动" (even though HEAD is an Aigit-Catch-Up merge).
    assert!(landed(&lab.ok(&w, &["land"])));
    lab.settle();
    let landed_st = lab.ok(&w, &["status", "--no-plugins"]);
    assert!(landed_st["status"].is_null(), "{landed_st}");
    assert_eq!(
        landed_st["unpublished"],
        json!({"commits": 0, "files": 0}),
        "{landed_st}"
    );
    let landed_text = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        landed_text.contains("这个目录没有进行中的改动。"),
        "{landed_text}"
    );
    assert!(!landed_text.contains("还没发布"), "{landed_text}");

    // A new commit on top of the clean catch-up merge counts only the new commit.
    lab.write(&w, "after-land.txt", "next\n");
    lab.git(&w, &["add", "after-land.txt"]);
    lab.git(&w, &["commit", "-q", "-m", "after land"]);
    let st4 = lab.ok(&w, &["status", "--no-plugins"]);
    assert_eq!(
        st4["unpublished"],
        json!({"commits": 1, "files": 1}),
        "{st4}"
    );
    let text4 = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        text4.contains("这个目录有 1 个提交还没发布（改了 1 个文件）。"),
        "{text4}"
    );

    // Bare repository reports `unpublished: null`.
    let bare = lab.root.join("bare.git");
    lab.git(
        &lab.root,
        &[
            "clone",
            "--bare",
            "-q",
            lab.repo().to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    lab.quiet(&bare, &["init"]);
    let bare_st = lab.ok(&bare, &["status", "--no-plugins"]);
    assert!(bare_st["unpublished"].is_null(), "{bare_st}");
}

#[test]
fn same_tree_commit_and_auto_catch_up_do_not_false_positive_as_unpublished() {
    let lab = Lab::new("status-unpub-no-fp");
    let w1 = lab.connect("w1");
    let w2 = lab.connect("w2");

    // Publish uncommitted edit, then commit exact same tree -> 0 unpublished.
    lab.set_line(&w1, "f.txt", 2, "published-v1");
    lab.ok(&w1, &["publish"]);
    lab.git(&w1, &["add", "f.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "commit same tree"]);
    let st_same = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st_same["unpublished"],
        json!({"commits": 0, "files": 0}),
        "{st_same}"
    );

    // Re-publish so `version.head` points to w1's commit, then peer lands unrelated file
    // and w1 auto-catches-up without publishing a new version -> still 0 unpublished.
    lab.ok(&w1, &["publish"]);
    lab.write(&w2, "peer.txt", "from peer\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    lab.wait_until("w1 auto catches up", || {
        lab.read(&w1, "peer.txt") == "from peer\n"
    });
    let st_cu = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st_cu["unpublished"],
        json!({"commits": 0, "files": 0}),
        "{st_cu}"
    );

    // Commit a new file on top of that catch-up merge -> only the 1 new file is counted.
    lab.write(&w1, "mine.txt", "mine\n");
    lab.git(&w1, &["add", "mine.txt"]);
    lab.git(&w1, &["commit", "-q", "-m", "after catch-up"]);
    let st_after = lab.ok(&w1, &["status", "--no-plugins"]);
    assert_eq!(
        st_after["unpublished"],
        json!({"commits": 1, "files": 1}),
        "{st_after}"
    );

    // Unpublished commit -> peer lands unrelated trunk files -> auto catch-up merge (no publish) ->
    // second unpublished commit: trunk files merged in by catch-up must NOT inflate unpublished.files.
    let w3 = lab.connect("w3");
    lab.write(&w3, "u1.txt", "u1\n");
    lab.git(&w3, &["add", "u1.txt"]);
    lab.git(&w3, &["commit", "-q", "-m", "unpub 1"]);
    lab.write(&w2, "trunk_x.txt", "x\n");
    lab.write(&w2, "trunk_y.txt", "y\n");
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    lab.wait_until("w3 auto catches up over unpublished commit", || {
        lab.read(&w3, "trunk_x.txt") == "x\n"
    });
    lab.write(&w3, "u2.txt", "u2\n");
    lab.git(&w3, &["add", "u2.txt"]);
    lab.git(&w3, &["commit", "-q", "-m", "unpub 2"]);
    let st_cross = lab.ok(&w3, &["status", "--no-plugins"]);
    assert!(st_cross["status"].is_null(), "{st_cross}");
    assert_eq!(
        st_cross["unpublished"],
        json!({"commits": 2, "files": 2}),
        "{st_cross}"
    );
}

#[test]
fn reverted_status_and_show_handle_single_and_multi_paragraph_messages_with_git_show() {
    let lab = Lab::new("status-reverted-hints");
    let repo = lab.repo();
    let w = lab.connect("w1");

    // 1. Single-paragraph legacy multi-machine yield format (no blank lines between title, body, Aigit-Multi-Yield).
    let base1 = lab.main();
    lab.write(&w, "shared.txt", "m2 change 1\n");
    let land1 = lab.ok(&w, &["land", "-m", "m2: edit shared v1"]);
    let c1 = land1["entry"]["change"].as_str().unwrap().to_string();
    let l1 = land1["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    let legacy_msg = "让路：和共有主干上先到的落地改了同一处（shared.txt），本机这几次落地先撤下\n内容没丢，在原来的落地提交里，要的话在新主干上重做。\nAigit-Multi-Yield: b0bd19849723af166d84d6375ed8e40c";
    let rev1 = lab.ok(&repo, &["revert", "--to", &base1, "-m", legacy_msg]);
    let r1 = rev1["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();

    // 2. Multi-paragraph format (blank lines between title, body, and Aigit-Multi-Yield).
    let base2 = lab.main();
    lab.write(&w, "other.txt", "m2 change 2\n");
    let land2 = lab.ok(&w, &["land", "-m", "m2: edit other v2"]);
    let c2 = land2["entry"]["change"].as_str().unwrap().to_string();
    let l2 = land2["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    let multi_msg = "让路：和共有主干上先到的落地改了同一处（other.txt），本机这几次落地先撤下\n\n内容没丢，在原来的落地提交里，要的话在新主干上重做。\n\nAigit-Multi-Yield: b0bd19849723af166d84d6375ed8e40c";
    let rev2 = lab.ok(&repo, &["revert", "--to", &base2, "-m", multi_msg]);
    let r2 = rev2["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();

    // 3. Long multi-line body (6 lines -> capped at 4 lines with overflow note).
    lab.write(&w, "long.txt", "long\n");
    let land3 = lab.ok(&w, &["land", "-m", "m2: edit long"]);
    let l3 = land3["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    let long_msg =
        "测试不通过\n\n第一行正文\n第二行正文\n第三行正文\n第四行正文\n第五行正文\n第六行正文";
    let rev3 = lab.ok(&repo, &["revert", &l3, "-m", long_msg]);
    let r3 = rev3["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();

    // 4. Default reason (no `-m`): omits default reason text, still prints `git show` recovery line.
    lab.write(&w, "def.txt", "def\n");
    let land4 = lab.ok(&w, &["land", "-m", "m2: default reason"]);
    let l4 = land4["entry"]["candidate"].as_str().unwrap().to_string();
    lab.settle();
    let _rev4 = lab.ok(&repo, &["revert", &l4]);
    lab.settle();

    // Inspect JSON `reverted` entries.
    let st = lab.ok(&w, &["status", "--no-plugins"]);
    let rows = st["reverted"].as_array().unwrap();
    let by_landing = |sha: &str| -> &Value {
        rows.iter()
            .find(|row| row["landing"].as_str() == Some(sha))
            .unwrap_or_else(|| panic!("missing reverted landing {sha} in {st}"))
    };

    let row1 = by_landing(&l1);
    assert_eq!(row1["default_reason"], false, "{row1}");
    assert!(
        !row1["reason"]
            .as_str()
            .unwrap()
            .contains("Aigit-Multi-Yield"),
        "legacy single-paragraph reason must strip Aigit-Multi-Yield: {row1}"
    );
    assert_eq!(
        row1["reason_body"], "内容没丢，在原来的落地提交里，要的话在新主干上重做。",
        "{row1}"
    );

    let row2 = by_landing(&l2);
    assert_eq!(row2["default_reason"], false, "{row2}");
    assert!(
        !row2["reason"]
            .as_str()
            .unwrap()
            .contains("Aigit-Multi-Yield"),
        "multi-paragraph reason must strip Aigit-Multi-Yield: {row2}"
    );
    assert_eq!(
        row2["reason_body"], "内容没丢，在原来的落地提交里，要的话在新主干上重做。",
        "{row2}"
    );

    let row3 = by_landing(&l3);
    assert_eq!(
        row3["reason_body"],
        "第一行正文\n第二行正文\n第三行正文\n第四行正文\n第五行正文\n第六行正文",
        "{row3}"
    );

    let row4 = by_landing(&l4);
    assert_eq!(row4["default_reason"], true, "{row4}");
    assert_eq!(row4["reason_body"], "", "{row4}");

    // Inspect human-readable `aigit status` text.
    let text = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        !text.contains("Aigit-Multi-Yield"),
        "status text must not leak Aigit-Multi-Yield:\n{text}"
    );
    assert!(
        !text.contains("已撤回"),
        "status reverted list must keep existing wording without '已撤回':\n{text}"
    );
    assert_eq!(
        text.matches("内容没丢，在原来的落地提交里，要的话在新主干上重做。")
            .count(),
        2,
        "both single- and multi-paragraph yield bodies must be printed:\n{text}"
    );
    for landing in [&l1, &l2, &l3, &l4] {
        let short = &landing[..8];
        assert!(
            text.contains(&format!(
                "原内容未丢：git show {short} 看原改动（要的话在新主干上重做）"
            )),
            "missing git show recovery line for {short}:\n{text}"
        );
    }
    // Long body capped at 4 lines with overflow note pointing to revert commit.
    assert!(text.contains("    第四行正文"), "{text}");
    assert!(!text.contains("第五行正文"), "{text}");
    assert!(
        text.contains(&format!("另有 2 行，完整说明见 git show {}", &r3[..8])),
        "{text}"
    );

    // Inspect `aigit show <change>` for both reverted changes.
    for (cid, land_sha, rev_sha) in [(&c1, &l1, &r1), (&c2, &l2, &r2)] {
        let shown = lab.text(&repo, &["show", cid]);
        assert!(shown.contains("[已撤回]"), "{shown}");
        assert!(!shown.contains("[已落地]"), "{shown}");
        assert!(
            shown.contains(&format!(
                "[已撤回]（落地 {}，被 {} 撤回；git show {}）",
                &land_sha[..8],
                &rev_sha[..8],
                &land_sha[..8]
            )),
            "show output must include landing & revert commit IDs:\n{shown}"
        );
    }
}
