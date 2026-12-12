//! Multi-machine shared-trunk tests for `aigit-test`:
//! - descendant advance (`last_tested` on second-parent side) is NOT rewritten (`auto`, `status`, `bisect`);
//! - bisect walks first-parent steps and drills into a merge commit's second-parent branch;
//! - JUnit `tests_gone` bisect also drills into a merge commit's side branch.

mod common;

use common::Lab;
use serde_json::json;
use std::fs;
use std::path::Path;

fn make_tree(lab: &Lab, base: &str, files: &[(&str, &str)]) -> String {
    let wt = lab.root.join("scratch-tree");
    if !wt.exists() {
        lab.git(
            &lab.repo(),
            &["worktree", "add", "--detach", wt.to_str().unwrap(), base],
        );
    } else {
        lab.git(&wt, &["checkout", "-q", "--detach", "--force", base]);
        lab.git(&wt, &["clean", "-fdx", "-q"]);
    }
    for (path, content) in files {
        lab.write(&wt, path, content);
    }
    lab.git(&wt, &["add", "-A"]);
    lab.git(&wt, &["write-tree"])
}

fn commit_landing(
    lab: &Lab,
    parent: &str,
    files: &[(&str, &str)],
    change: &str,
    title: &str,
) -> (String, String) {
    let tree = make_tree(lab, parent, files);
    let ver_msg = format!("{title}\n\nAigit-Change: {change}\n");
    let ver = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", parent, "-m", &ver_msg],
    );
    lab.git(
        &lab.repo(),
        &["update-ref", &format!("refs/aigit/v/{ver}"), &ver],
    );
    let land_msg = format!("{title}\n\nAigit-Change: {change}\nAigit-Version: {ver}\n");
    let land = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", parent, "-m", &land_msg],
    );
    (ver, land)
}

fn publish_versions(lab: &Lab, items: &[(&str, &str)]) {
    for (change, ver) in items {
        let pub_req = json!({"protocol": 2, "op": "publish", "change": change, "commit": ver});
        let r = lab.aigit_raw(&lab.repo(), &["request"], &[], Some(&pub_req.to_string()));
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(r.json["ok"], true, "{}", r.out);
    }
}

fn merge_and_advance(lab: &Lab, p1: &str, p2: &str, files: &[(&str, &str)], msg: &str) -> String {
    let tree = make_tree(lab, p1, files);
    let m = lab.git(
        &lab.repo(),
        &["commit-tree", &tree, "-p", p1, "-p", p2, "-m", msg],
    );
    let adv_req = json!({"protocol": 2, "op": "advance", "commit": m, "shared": true});
    let r = lab.aigit_raw(&lab.repo(), &["request"], &[], Some(&adv_req.to_string()));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    m
}

fn norm(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

#[test]
fn bisect_drills_into_second_parent_of_merge_commit() {
    let lab = Lab::new("merge-bisect-p2");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo 'side broke a' >&2; exit 1; fi",
        ],
    );

    let base = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);

    // First-parent line: A1 modifies b/file.txt (passes).
    let w1 = lab.connect("w1");
    let a1 = lab.land_file(&w1, "b/file.txt", "ok-a1\n");

    // Second-parent branch off `base`: S1 (good) -> S2 (BAD!) -> S3 (good edit, keeps bad).
    let ch1 = "11111111111111111111111111111111";
    let ch2 = "22222222222222222222222222222222";
    let ch3 = "33333333333333333333333333333333";
    let (v1, s1) = commit_landing(&lab, &base, &[("a/extra.txt", "s1\n")], ch1, "side s1");
    let (v2, s2) = commit_landing(&lab, &s1, &[("a/file.txt", "bad-s2\n")], ch2, "side s2");
    let (v3, s3) = commit_landing(&lab, &s2, &[("a/more.txt", "s3\n")], ch3, "side s3");

    // Merge M(p1=A1, p2=S3) and bring it into trunk with shared advance.
    let m = merge_and_advance(
        &lab,
        &a1,
        &s3,
        &[
            ("a/extra.txt", "s1\n"),
            ("a/file.txt", "bad-s2\n"),
            ("a/more.txt", "s3\n"),
        ],
        "merge side branch",
    );
    publish_versions(&lab, &[(ch1, &v1), (ch2, &v2), (ch3, &v3)]);

    let run = lab.test_run(false);
    assert_eq!(run["passed"], false, "{run}");

    let st = lab.test_status();
    let f = &st["failures"][0];
    assert_eq!(f["state"], "failing", "{st}");
    assert_eq!(
        f["culprit"]["commit"], s2,
        "bisect must pinpoint side-branch commit S2 (not merge {m}): {st}"
    );
    assert_eq!(f["culprit"]["change"], ch2, "{st}");
    assert_eq!(f["culprit"]["external"], false, "{st}");

    let note = lab.git(&lab.repo(), &["notes", "--ref=aigit", "show", &m]);
    assert!(
        note.contains(&format!("culprit: {s2}")),
        "note on merge commit should name S2:\n{note}"
    );
}

#[test]
fn bisect_blames_merge_commit_when_both_parents_pass() {
    let lab = Lab::new("merge-bisect-semantic");
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q x a/file.txt && grep -q y b/file.txt; then echo 'merge conflict' >&2; exit 1; fi",
        ],
    );

    let base = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let a1 = lab.land_file(&w1, "a/file.txt", "x\n");

    let ch_s = "44444444444444444444444444444444";
    let (vs, s1) = commit_landing(&lab, &base, &[("b/file.txt", "y\n")], ch_s, "side y");

    // Both A1 and S1 pass individually; only their combination M fails.
    let m = merge_and_advance(&lab, &a1, &s1, &[("b/file.txt", "y\n")], "merge x and y");
    publish_versions(&lab, &[(ch_s, &vs)]);

    let run = lab.test_run(false);
    assert_eq!(run["passed"], false, "{run}");

    let st = lab.test_status();
    let f = &st["failures"][0];
    assert_eq!(f["state"], "failing", "{st}");
    assert_eq!(
        f["culprit"]["commit"], m,
        "when both parents pass, bisect must blame merge commit M: {st}"
    );
}

fn configure_ab_blocks(lab: &Lab, log: &Path) {
    let log_s = norm(log);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.a.cmd",
            &format!("echo \"a:$AIGIT_TEST_COMMIT\" >> '{log_s}'"),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.block.b.cmd",
            &format!(
                "echo \"b:$AIGIT_TEST_COMMIT\" >> '{log_s}'; if grep -q bad b/file.txt; then echo 'b broke' >&2; exit 1; fi"
            ),
        ],
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.b.paths", "b/**"]);
}

#[test]
fn descendant_via_second_parent_is_not_rewritten_for_status_and_auto() {
    let lab = Lab::new("merge-descendant");
    let log = lab.root.join("runs.log");
    configure_ab_blocks(&lab, &log);

    let base = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);

    // Local machine lands A1 on a/file.txt and tests it -> last_tested = last_passed = A1.
    let wa = lab.connect("wa");
    let a1 = lab.land_file(&wa, "a/file.txt", "from-a1\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    fs::write(&log, "").unwrap();

    // Shared trunk advances with B1 (touches b/file.txt), merges A1 as p2 -> M, then adds C1.
    let ch_b1 = "55555555555555555555555555555555";
    let ch_c1 = "66666666666666666666666666666666";
    let (vb1, b1) = commit_landing(
        &lab,
        &base,
        &[("b/file.txt", "ok-b1\n")],
        ch_b1,
        "remote b1",
    );
    let m_tree = make_tree(
        &lab,
        &b1,
        &[("a/file.txt", "from-a1\n"), ("b/file.txt", "ok-b1\n")],
    );
    let m = lab.git(
        &lab.repo(),
        &[
            "commit-tree",
            &m_tree,
            "-p",
            &b1,
            "-p",
            &a1,
            "-m",
            "merge local a1 into shared b1",
        ],
    );
    let (vc1, c1) = commit_landing(&lab, &m, &[("b/extra.txt", "ok-c1\n")], ch_c1, "remote c1");
    let adv_req = json!({"protocol": 2, "op": "advance", "commit": c1, "shared": true});
    let r = lab.aigit_raw(&lab.repo(), &["request"], &[], Some(&adv_req.to_string()));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["ok"], true, "{}", r.out);
    publish_versions(&lab, &[(ch_b1, &vb1), (ch_c1, &vc1)]);

    // 1. status: untested counts the 2 first-parent steps [M, C1], not fallback [C1].
    let st = lab.test_status();
    assert_eq!(
        st["untested"]["commits"],
        json!([m, c1]),
        "A1 is ancestor of C1 via p2 of M, so untested steps must be [M, C1]: {st}"
    );
    assert_eq!(st["untested"]["count"], 2, "{st}");

    // 2. auto/part mode: diff A1..C1 only touched b/**, so ONLY block b runs.
    let run = lab.test_run(false);
    assert_eq!(run["passed"], true, "{run}");
    let ran = fs::read_to_string(&log).unwrap();
    assert!(
        ran.lines().any(|l| l.starts_with("b:")),
        "block b should run:\n{ran}"
    );
    assert!(
        !ran.lines().any(|l| l.starts_with("a:")),
        "A1 -> C1 is NOT a rewrite; block a must not run:\n{ran}"
    );
}

#[test]
fn bisect_from_second_parent_last_good_finds_first_parent_culprit() {
    let lab = Lab::new("merge-desc-bisect");
    let log = lab.root.join("runs.log");
    configure_ab_blocks(&lab, &log);

    let base = lab.main();
    assert_eq!(lab.test_run(false)["passed"], true);

    // Local lands A1 (good, a/file.txt) and passes -> last_good = A1.
    let wa = lab.connect("wa");
    let a1 = lab.land_file(&wa, "a/file.txt", "from-a1\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    // Shared trunk from base has B1 (BAD! breaks b/file.txt), then M(p1=B1, p2=A1).
    let ch_b1 = "77777777777777777777777777777777";
    let (vb1, b1) = commit_landing(
        &lab,
        &base,
        &[("b/file.txt", "bad-b1\n")],
        ch_b1,
        "remote b1",
    );
    let m = merge_and_advance(
        &lab,
        &b1,
        &a1,
        &[("a/file.txt", "from-a1\n"), ("b/file.txt", "bad-b1\n")],
        "merge a1 into bad b1",
    );
    publish_versions(&lab, &[(ch_b1, &vb1)]);

    let run = lab.test_run(false);
    assert_eq!(run["passed"], false, "{run}");
    let st = lab.test_status();
    let fb = st["failures"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["block"] == "b")
        .unwrap_or_else(|| panic!("expected block b failure: {st}"));
    assert_eq!(
        fb["culprit"]["commit"], b1,
        "bisect from p2 last_good A1 to M={m} must find B1 (not HistoryRewritten): {st}"
    );
    assert_eq!(fb["culprit"]["change"], ch_b1, "{st}");
}

#[test]
fn gone_test_bisect_drills_into_second_parent_of_merge() {
    let lab = Lab::new("merge-gone-p2");
    // Script emits JUnit XML listing whichever test names appear in a/tests.txt.
    let cmd = concat!(
        "mkdir -p target && { ",
        "echo '<testsuite name=\"s\">'; ",
        "while read -r t; do [ -n \"$t\" ] && echo \"<testcase classname='s' name='$t' file='a/tests.txt'/>\"; done < a/tests.txt; ",
        "echo '</testsuite>'; ",
        "} > target/junit.xml"
    );
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.cmd", cmd]);
    lab.git(&lab.repo(), &["config", "aigit-test.block.a.paths", "a/**"]);
    lab.git(
        &lab.repo(),
        &["config", "aigit-test.block.a.report", "target/junit.xml"],
    );

    let wa = lab.connect("wa");
    let base = lab.land_file(&wa, "a/tests.txt", "keep\nvanish\n");
    assert_eq!(lab.test_run(false)["passed"], true);

    // First parent: A1 adds unrelated a/note.txt, keeps both tests.
    let a1 = lab.land_file(&wa, "a/note.txt", "a1\n");

    // Second parent off base: S1 deletes `vanish`, S2 adds a/other.txt (still without `vanish`).
    let ch_s1 = "88888888888888888888888888888888";
    let ch_s2 = "99999999999999999999999999999999";
    let (vs1, s1) = commit_landing(
        &lab,
        &base,
        &[("a/tests.txt", "keep\n")],
        ch_s1,
        "drop vanish",
    );
    let (vs2, s2) = commit_landing(&lab, &s1, &[("a/other.txt", "s2\n")], ch_s2, "touch other");

    let m = merge_and_advance(
        &lab,
        &a1,
        &s2,
        &[("a/tests.txt", "keep\n"), ("a/other.txt", "s2\n")],
        "merge side dropping test",
    );
    publish_versions(&lab, &[(ch_s1, &vs1), (ch_s2, &vs2)]);

    let run = lab.test_run(false);
    assert_eq!(run["passed"], true, "{run}");

    let st = lab.test_status();
    let gone_alarm = st["alarms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "tests_gone")
        .unwrap_or_else(|| panic!("expected tests_gone alarm: {st}"));
    assert_eq!(
        gone_alarm["culprit_commit"], s1,
        "tests_gone bisect must pinpoint S1 (not merge {m}): {st}"
    );
}
