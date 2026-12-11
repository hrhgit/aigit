//! `aigit status` peer conflict formatting: directory name, >5-file truncation,
//! and relay detection (direct ancestor and `git cherry`).
mod common;

use common::{Lab, landed};

#[test]
fn status_shows_peer_dir_name_truncates_over_five_files_and_marks_relay_by_ancestor_and_cherry() {
    let lab = Lab::new("peer-conflict-status");
    lab.no_follow();
    let repo = lab.repo();

    for i in 1..=6 {
        lab.write(&repo, &format!("f{i}.txt"), "line1\nline2\nline3\n");
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "add six files"]);
    lab.ok(&repo, &["ls"]);
    lab.settle();

    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));

    // 1. Genuine parallel edits across 6 files: status shows dir name, truncates
    //    at 5 files with "等共 6 个文件", and does NOT mark as relay.
    for i in 1..=6 {
        lab.write(
            &w1,
            &format!("f{i}.txt"),
            &format!("line1\nw1-{i}\nline3\n"),
        );
        lab.write(
            &w2,
            &format!("f{i}.txt"),
            &format!("line1\nw2-{i}\nline3\n"),
        );
    }
    lab.quiet(&w1, &["publish", "--title", "w1 parallel"]);
    lab.quiet(&w2, &["publish", "--title", "w2 parallel"]);

    let st_par_json = lab.quiet(&w2, &["status", "--no-plugins"]);
    let conflict = &st_par_json["status"]["conflicts"][0];
    assert_eq!(conflict["contained_in_head"], false, "{st_par_json}");
    assert_eq!(conflict["dir"]["gone"], false, "{st_par_json}");
    assert!(
        conflict["dir"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("w1")),
        "{st_par_json}"
    );
    let st_par_txt = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(st_par_txt.contains("目录 w1"), "{st_par_txt}");
    assert!(
        st_par_txt.contains("f1.txt、f2.txt、f3.txt、f4.txt、f5.txt 等共 6 个文件"),
        "{st_par_txt}"
    );
    assert!(!st_par_txt.contains("f6.txt"), "{st_par_txt}");
    assert!(!st_par_txt.contains("像是接力留下的"), "{st_par_txt}");

    // 2. Relay method 1 (direct ancestor): w1 commits C_W1 and publishes;
    //    w2 fast-forwards onto C_W1 and edits further.
    lab.git(&w1, &["add", "-A"]);
    lab.git(&w1, &["commit", "-q", "-m", "w1 committed"]);
    let c_w1 = lab.git(&w1, &["rev-parse", "HEAD"]);
    lab.quiet(&w1, &["publish"]);

    let w_anc = lab.connect("w_anc");
    lab.git(&w_anc, &["merge", "--ff-only", &c_w1]);
    for i in 1..=6 {
        lab.write(
            &w_anc,
            &format!("f{i}.txt"),
            &format!("line1\nw_anc-{i}\nline3\n"),
        );
    }
    lab.git(&w_anc, &["add", "-A"]);
    lab.git(&w_anc, &["commit", "-q", "-m", "w_anc follow-up"]);
    lab.quiet(&w_anc, &["publish", "--title", "relay ancestor"]);

    assert_eq!(
        lab.git_code(&w_anc, &["merge-base", "--is-ancestor", &c_w1, "HEAD"])
            .0,
        0
    );
    let anc_json = lab.quiet(&w_anc, &["status", "--no-plugins"]);
    let anc_c1 = anc_json["status"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["dir"]["path"].as_str().is_some_and(|p| p.ends_with("w1")))
        .expect("conflict with w1");
    assert_eq!(anc_c1["contained_in_head"], true, "{anc_json}");
    let anc_txt = lab.text(&w_anc, &["status", "--no-plugins"]);
    assert!(
        anc_txt.contains("目录 w1")
            && anc_txt
                .contains("等共 6 个文件（它的提交都已在这个目录里，像是接力留下的，可以关掉）"),
        "{anc_txt}"
    );

    // Uncommitted edit in w1 breaks containment (w1 now has content not in w_anc).
    lab.write(&w1, "extra_uncommitted.txt", "only in w1\n");
    lab.quiet(&w1, &["publish"]);
    let anc_dirty = lab.quiet(&w_anc, &["status", "--no-plugins"]);
    let anc_dirty_c1 = anc_dirty["status"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["dir"]["path"].as_str().is_some_and(|p| p.ends_with("w1")))
        .expect("conflict with w1");
    assert_eq!(anc_dirty_c1["contained_in_head"], false, "{anc_dirty}");

    // Restore w1 clean at c_w1.
    std::fs::remove_file(w1.join("extra_uncommitted.txt")).unwrap();
    lab.quiet(&w1, &["publish"]);

    // 3. Relay method 2 (cross-base cherry-pick via `git cherry`): advance main
    //    with an unrelated landing, start w_cherry on new main, cherry-pick C_W1,
    //    then refine f1.txt.
    let lander = lab.connect("lander");
    lab.write(&lander, "unrelated.txt", "advance main\n");
    assert!(landed(&lab.ok(&lander, &["land"])));
    lab.settle();

    let w_cherry = lab.connect("w_cherry");
    lab.git(&w_cherry, &["cherry-pick", &c_w1]);
    lab.write(&w_cherry, "f1.txt", "line1\nw_cherry-1\nline3\n");
    lab.git(&w_cherry, &["add", "-A"]);
    lab.git(&w_cherry, &["commit", "-q", "-m", "w_cherry refine"]);
    lab.quiet(&w_cherry, &["publish", "--title", "relay cherry"]);

    // Verify it truly exercises `git cherry` (not direct ancestor).
    assert_ne!(
        lab.git_code(&w_cherry, &["merge-base", "--is-ancestor", &c_w1, "HEAD"])
            .0,
        0
    );
    let ch_json = lab.quiet(&w_cherry, &["status", "--no-plugins"]);
    let ch_c1 = ch_json["status"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["dir"]["path"].as_str().is_some_and(|p| p.ends_with("w1")))
        .expect("conflict with w1");
    assert_eq!(ch_c1["contained_in_head"], true, "{ch_json}");
    let ch_txt = lab.text(&w_cherry, &["status", "--no-plugins"]);
    assert!(
        ch_txt.contains("目录 w1")
            && ch_txt.contains("（它的提交都已在这个目录里，像是接力留下的，可以关掉）"),
        "{ch_txt}"
    );

    // An extra commit in w1 not cherry-picked into w_cherry must clear the relay note.
    lab.write(&w1, "w1_second.txt", "not picked\n");
    lab.git(&w1, &["add", "-A"]);
    lab.git(&w1, &["commit", "-q", "-m", "w1 second commit"]);
    lab.quiet(&w1, &["publish"]);
    let ch_after = lab.quiet(&w_cherry, &["status", "--no-plugins"]);
    let ch_after_c1 = ch_after["status"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["dir"]["path"].as_str().is_some_and(|p| p.ends_with("w1")))
        .expect("conflict with w1");
    assert_eq!(ch_after_c1["contained_in_head"], false, "{ch_after}");
}

#[test]
fn status_truncates_main_conflict_over_five_files() {
    let lab = Lab::new("main-conflict-truncate");
    lab.no_follow();
    let repo = lab.repo();

    for i in 1..=6 {
        lab.write(&repo, &format!("m{i}.txt"), "a\nb\nc\n");
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "add m1..m6"]);
    lab.ok(&repo, &["ls"]);
    lab.settle();

    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    for i in 1..=6 {
        lab.write(&w1, &format!("m{i}.txt"), &format!("a\nmain-{i}\nc\n"));
        lab.write(&w2, &format!("m{i}.txt"), &format!("a\nw2-{i}\nc\n"));
    }
    lab.quiet(&w2, &["publish"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    let txt = lab.text(&w2, &["status", "--no-plugins"]);
    assert!(
        txt.contains("和主干冲突：m1.txt、m2.txt、m3.txt、m4.txt、m5.txt 等共 6 个文件"),
        "{txt}"
    );
    assert!(!txt.contains("m6.txt"), "{txt}");
}
