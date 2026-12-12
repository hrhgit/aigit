//! The smallest cases of the conflict-check review (kfixcf2, S1–S9): each
//! is checked against what `git merge-tree` itself says, in both modes
//! (default and `AIGIT_NO_LIB=1`). See docs/core/merge-check.md.
mod common;
mod merging;

use common::Lab;
use merging::{
    blob, commit_index_info, conflict_partners, git_merge, make_commit, merge_trees_started,
    publish_raw,
};
use serde_json::Value;
use std::path::PathBuf;

const C1: &str = "11111111111111111111111111111111";
const C2: &str = "22222222222222222222222222222222";
const C3: &str = "33333333333333333333333333333333";

/// A lab whose main is one commit with `files`, read by the center.
fn seeded(name: &str, files: &[(&str, &str)]) -> (Lab, PathBuf, String) {
    let mut lab = Lab::new(name);
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    lab.no_follow();
    let repo = lab.repo();
    for (path, body) in files {
        lab.write(&repo, path, body);
    }
    lab.git(&repo, &["add", "-A"]);
    lab.git(&repo, &["commit", "-q", "-m", "seed"]);
    let m0 = lab.git(&repo, &["rev-parse", "HEAD"]);
    move_main(&lab, &m0);
    (lab, repo, m0)
}

/// Main moves to `commit`, and the center reads it.
fn move_main(lab: &Lab, commit: &str) {
    lab.git(&lab.repo(), &["update-ref", "refs/aigit/main", commit]);
    lab.quiet(&lab.repo(), &["ls"]);
}

fn lines(n: usize, tag: &str) -> String {
    (1..=n).map(|i| format!("{tag} line {i}\n")).collect()
}

fn conflicts_of(lab: &Lab, change: &str) -> Vec<Value> {
    let st = lab.ok(&lab.repo(), &["show", change]);
    st["conflicts"].as_array().unwrap().clone()
}

fn paths_with(lab: &Lab, change: &str, with: Option<&str>) -> Vec<String> {
    conflicts_of(lab, change)
        .into_iter()
        .find(|c| c["with"].as_str() == with)
        .map(|c| common::strings(&c["paths"]))
        .unwrap_or_default()
}

// S1：重复的边界行会让 git 把纯增、纯删的块滑过去，4 行单块和 28 字节双块都真冲突；
// 两两冲突和与主干的冲突都要报出来，和 git merge-tree 一致。
#[test]
fn s1_edits_that_slide_over_repeated_lines_conflict_as_git_says() {
    let (lab, repo, m0) = seeded("review-s1", &[("f.txt", "a\nx\nx\nb\n")]);
    let v1 = make_commit(&lab, &repo, &m0, C1, &[("f.txt", Some("a\nx\nx\nB\n"))]);
    let v2 = make_commit(&lab, &repo, &m0, C2, &[("f.txt", Some("a\nM\na\nx\nb\n"))]);
    assert!(
        git_merge(&lab, &repo, &m0, &v1, &v2).is_some(),
        "git says conflict"
    );
    publish_raw(&lab, C1, &v1);
    publish_raw(&lab, C2, &v2);
    assert!(conflict_partners(&lab, C1).contains(C2));

    // Two hunks against main.
    let (lab, repo, m0) = seeded("review-s1-main", &[("f.txt", "0\n1\nx\n2\n")]);
    let m1 = make_commit(&lab, &repo, &m0, C2, &[("f.txt", Some("0\n1\nx\nB\n"))]);
    move_main(&lab, &m1);
    let v3 = make_commit(
        &lab,
        &repo,
        &m0,
        C3,
        &[("f.txt", Some("A\n1\nx\ny\nx\n2\n"))],
    );
    assert!(
        git_merge(&lab, &repo, &m0, &v3, &m1).is_some(),
        "git says conflict"
    );
    publish_raw(&lab, C3, &v3);
    assert!(conflict_partners(&lab, C3).contains("MAIN"));
}

// S2：两两都不冲突的三方（主干、x、y），x 落到主干后 y 再并进来会冲突；照 git 报出。
#[test]
fn s2_pairwise_clean_triple_still_conflicts_as_git_says() {
    let (lab, repo, m0) = seeded("review-s2", &[("f.txt", "a\nd\nd\nc\nd\n")]);
    let m1 = make_commit(
        &lab,
        &repo,
        &m0,
        C3,
        &[("f.txt", Some("a\nb\nX\nd\nd\nc\nd\n"))],
    );
    move_main(&lab, &m1);
    let x = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("f.txt", Some("a\nd\nX\nX\nX\na\nd\n"))],
    );
    let y = make_commit(
        &lab,
        &repo,
        &m0,
        C2,
        &[("f.txt", Some("a\nd\nd\nc\nd\nc\nY\n"))],
    );
    for (a, b) in [(&x, &m1), (&y, &m1), (&x, &y)] {
        assert!(
            git_merge(&lab, &repo, &m0, a, b).is_none(),
            "pairwise clean"
        );
    }
    publish_raw(&lab, C1, &x);
    publish_raw(&lab, C2, &y);
    assert!(
        conflict_partners(&lab, C1).contains(C2),
        "{:?}",
        conflicts_of(&lab, C1)
    );
}

// S3：仓库里提交了 .gitattributes 指定自定义合并驱动，驱动对两边不对称时，
// 同基线（不落后、落后但不相交两种）也要两个方向都合，报出冲突。
#[test]
fn s3_asymmetric_custom_driver_is_checked_both_ways() {
    for behind in [false, true] {
        let attrs = "f.txt merge=asym\n";
        let (lab, repo, m0) = seeded(
            &format!("review-s3-{behind}"),
            &[(".gitattributes", attrs), ("f.txt", "base\n")],
        );
        let script = lab.root.join("asym.sh");
        std::fs::write(&script, "grep -q WIN \"$1\"\n").unwrap();
        let driver = format!("sh {} %A", script.display());
        lab.git(&repo, &["config", "merge.asym.driver", &driver]);
        if behind {
            let m1 = make_commit(&lab, &repo, &m0, C3, &[("g.txt", Some("main\n"))]);
            move_main(&lab, &m1);
        }
        let v1 = make_commit(&lab, &repo, &m0, C1, &[("f.txt", Some("one\n"))]);
        let v2 = make_commit(&lab, &repo, &m0, C2, &[("f.txt", Some("WIN\n"))]);
        publish_raw(&lab, C1, &v1);
        publish_raw(&lab, C2, &v2);
        assert!(
            conflict_partners(&lab, C1).contains(C2),
            "behind={behind}: {:?}",
            conflicts_of(&lab, C1)
        );
    }
}

// S4：主干上有不是 UTF-8 的文件名时，落后的改动照样能看到和主干、和彼此的冲突。
#[test]
fn s4_non_utf8_name_on_main_does_not_hide_conflicts() {
    let body = lines(8, "row");
    let (lab, repo, m0) = seeded("review-s4", &[("f.txt", &body)]);
    let odd = blob(&lab, &repo, b"odd\n");
    let main_f = blob(
        &lab,
        &repo,
        body.replace("row line 2\n", "MAIN\n").as_bytes(),
    );
    let mut info = format!("100644 {odd}\t").into_bytes();
    info.extend_from_slice(b"bad\xff.bin\n");
    info.extend_from_slice(format!("100644 {main_f}\tf.txt\n").as_bytes());
    let m1 = commit_index_info(&lab, &repo, &m0, &info, "main\n");
    move_main(&lab, &m1);

    let v3 = make_commit(
        &lab,
        &repo,
        &m0,
        C3,
        &[("f.txt", Some(&body.replace("row line 2\n", "C3\n")))],
    );
    publish_raw(&lab, C3, &v3);
    assert!(conflict_partners(&lab, C3).contains("MAIN"));

    let v1 = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("f.txt", Some(&body.replace("row line 6\n", "A\n")))],
    );
    let v2 = make_commit(
        &lab,
        &repo,
        &m0,
        C2,
        &[("f.txt", Some(&body.replace("row line 6\n", "B\n")))],
    );
    publish_raw(&lab, C1, &v1);
    publish_raw(&lab, C2, &v2);
    assert!(conflict_partners(&lab, C1).contains(C2));
}

// S5：一次重算在旧规则下算的过程中规则变了，它的结果不写进冲突表（不靠手工补的重算记号）。
#[test]
fn s5_refresh_under_old_rules_does_not_overwrite_conflicts() {
    let body = lines(6, "row");
    let (lab, repo, m0) = seeded("review-s5", &[("f.txt", &body)]);
    let v1 = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("f.txt", Some(&body.replace("row line 3\n", "A\n")))],
    );
    let v2 = make_commit(
        &lab,
        &repo,
        &m0,
        C2,
        &[("f.txt", Some(&body.replace("row line 3\n", "B\n")))],
    );
    publish_raw(&lab, C1, &v1);
    // A publish answered once, repeated below: re-sending reconciles under the new rules.
    let v3 = make_commit(&lab, &repo, &m0, C3, &[("g.txt", Some("c3\n"))]);
    let replay = serde_json::json!({"op": "publish", "change": C3, "commit": v3});
    assert_eq!(lab.request(replay.clone()).code, 0);
    let gate = lab.root.join("gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("refresh_before_write={}", gate.display());
    let req = serde_json::json!({
        "protocol": 2, "op": "publish", "change": C2, "commit": v2
    })
    .to_string();
    let p1 = std::thread::scope(|s| {
        let h = s.spawn(|| {
            lab.run(
                &repo,
                &["request"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                Some(&req),
            )
        });
        lab.wait_until("P1 paused", || {
            gate.join("reached").exists() || h.is_finished()
        });
        assert!(gate.join("reached").exists());
        // The rules change (union: no conflict); a replay works it all out
        // under them after waiting its turn, and finishes first.
        lab.git(&repo, &["config", "merge.default", "union"]);
        assert_eq!(lab.request(replay).code, 0);
        std::fs::write(gate.join("go"), "").unwrap();
        h.join().unwrap()
    });
    assert_eq!(p1.code, 0, "{} {}", p1.out, p1.err);
    assert!(
        conflicts_of(&lab, C2).is_empty(),
        "{:?}",
        conflicts_of(&lab, C2)
    );
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    let stale: i64 = db
        .query_row("SELECT COUNT(*) FROM stale", [], |r| r.get(0))
        .unwrap();
    let rows: i64 = db
        .query_row("SELECT COUNT(*) FROM conflicts", [], |r| r.get(0))
        .unwrap();
    assert_eq!((stale, rows), (0, 0));
}

/// Two changes on the same line of `f.txt`, on main: conflicting unless the
/// attributes in effect say `merge=union`.
fn same_line_pair(name: &str) -> (Lab, PathBuf) {
    let body = lines(6, "row");
    let (lab, repo, m0) = seeded(name, &[("f.txt", &body)]);
    let v1 = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("f.txt", Some(&body.replace("row line 3\n", "A\n")))],
    );
    let v2 = make_commit(
        &lab,
        &repo,
        &m0,
        C2,
        &[("f.txt", Some(&body.replace("row line 3\n", "B\n")))],
    );
    publish_raw(&lab, C1, &v1);
    publish_raw(&lab, C2, &v2);
    assert!(conflict_partners(&lab, C1).contains(C2));
    (lab, repo)
}

fn fingerprint(lab: &Lab) -> String {
    lab.ok(&lab.repo(), &["status"])["merge_rules"]
        .as_str()
        .unwrap()
        .to_string()
}

// S6：相对路径和 `~//` 写法的 core.attributesFile 照 git 的规则找（相对路径对着合并时 git
// 运行的公共 git 目录），文件内容变了指纹跟着变，冲突照新规则重算。
#[test]
fn s6_relative_and_double_slash_attributes_files_count() {
    for (setting, file) in [
        ("my.attrs", "repo/.git/my.attrs"),
        ("~//sub/attrs", "sub/attrs"),
    ] {
        let (lab, repo) = same_line_pair(&format!("review-s6-{}", file.len()));
        lab.git(&repo, &["config", "core.attributesFile", setting]);
        let before = fingerprint(&lab);
        let path = lab.root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "f.txt merge=union\n").unwrap();
        assert_ne!(fingerprint(&lab), before, "{setting}");
        lab.quiet(&repo, &["ls"]);
        assert!(
            conflicts_of(&lab, C1).is_empty(),
            "{setting}: {:?}",
            conflicts_of(&lab, C1)
        );
        std::fs::write(&path, "f.txt -merge\n").unwrap();
        lab.quiet(&repo, &["ls"]);
        assert!(conflict_partners(&lab, C1).contains(C2), "{setting}");
    }
}

// S7：core.ignoreCase、filter.*、git 版本都算进合并规则的缓存键：改了就重算，结果和 git 一致。
// 它们是本机安装的设定，不进给别的机器比对的指纹（`merge_rules`，见 kernel_merge_rules）。
#[test]
fn s7_ignore_case_filters_and_git_version_count() {
    let (mut lab, repo) = same_line_pair("review-s7");
    std::fs::write(
        lab.repo().join(".git/info/attributes"),
        "F.TXT merge=union\n",
    )
    .unwrap();
    lab.git(&repo, &["config", "core.ignoreCase", "false"]);
    lab.quiet(&repo, &["ls"]);
    assert!(conflict_partners(&lab, C1).contains(C2));
    let (before, key) = (fingerprint(&lab), rules_key(&lab));
    lab.git(&repo, &["config", "core.ignoreCase", "true"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(fingerprint(&lab), before, "ignoreCase is per machine");
    assert_ne!(rules_key(&lab), key, "ignoreCase is in the cache key");
    assert!(
        conflicts_of(&lab, C1).is_empty(),
        "{:?}",
        conflicts_of(&lab, C1)
    );

    let (before, key) = (fingerprint(&lab), rules_key(&lab));
    lab.git(&repo, &["config", "filter.lower.clean", "tr A-Z a-z"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        fingerprint(&lab),
        before,
        "filters count only under renormalize"
    );
    assert_ne!(rules_key(&lab), key, "filters are in the cache key");

    // Another git: the merges remembered are of the old one.
    let old = rules_key(&lab);
    lab.env
        .push(("AIGIT_TEST_GIT_VERSION".into(), "git version 2.45.0".into()));
    // `show` syncs the rules in every mode (`ls` and an idle `status`
    // do not without the library: S11).
    lab.quiet(&repo, &["show", C1]);
    assert_ne!(rules_key(&lab), old, "a new git is a new cache key");
}

fn rules_key(lab: &Lab) -> String {
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.query_row("SELECT value FROM meta WHERE key='merge_rules'", [], |r| {
        r.get(0)
    })
    .unwrap()
}

// S8：跨基线的“幽灵目录改名”和“改名劫持”：别的改动先落地后，落后的改动会冲突，提前报出。
#[test]
fn s8_cross_base_renames_are_paired() {
    // Ghost directory rename: main emptied dir1; c1 (old base) adds to it;
    // c2 adds dir1's old files under dir2.
    let files: Vec<(String, String)> = ["a", "b", "c"]
        .iter()
        .map(|n| (format!("dir1/{n}.txt"), lines(20, n)))
        .collect();
    let seed: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_str()))
        .collect();
    let (lab, repo, m0) = seeded("review-s8-ghost", &seed);
    let gone: Vec<(&str, Option<&str>)> = files.iter().map(|(p, _)| (p.as_str(), None)).collect();
    let m1 = make_commit(&lab, &repo, &m0, C3, &gone);
    move_main(&lab, &m1);
    let v1 = make_commit(&lab, &repo, &m0, C1, &[("dir1/new.txt", Some("new\n"))]);
    let moved: Vec<(String, String)> = files
        .iter()
        .map(|(p, b)| (p.replace("dir1", "dir2"), b.clone()))
        .collect();
    let adds: Vec<(&str, Option<&str>)> = moved
        .iter()
        .map(|(p, b)| (p.as_str(), Some(b.as_str())))
        .collect();
    let v2 = make_commit(&lab, &repo, &m1, C2, &adds);
    let m2 = make_commit(&lab, &repo, &m1, C3, &adds);
    assert!(
        git_merge(&lab, &repo, &m0, &v1, &m2).is_some(),
        "git: c1 conflicts once c2 lands"
    );
    publish_raw(&lab, C1, &v1);
    publish_raw(&lab, C2, &v2);
    assert!(
        conflict_partners(&lab, C1).contains(C2),
        "{:?}",
        conflicts_of(&lab, C1)
    );

    // Rename stealing: main renamed foo -> bar with many edits; c2 adds a
    // file far closer to the old foo, which then takes the rename over.
    let foo = lines(20, "foo");
    let (lab, repo, m0) = seeded("review-s8-steal", &[("foo.txt", &foo)]);
    let mut bar = foo.clone();
    for i in [5, 7, 9, 11, 13, 15, 17] {
        bar = bar.replace(&format!("foo line {i}\n"), &format!("bar {i}\n"));
    }
    let m1 = make_commit(
        &lab,
        &repo,
        &m0,
        C3,
        &[("foo.txt", None), ("bar.txt", Some(&bar))],
    );
    move_main(&lab, &m1);
    let v1 = make_commit(
        &lab,
        &repo,
        &m0,
        C1,
        &[("foo.txt", Some(&foo.replace("foo line 2\n", "c1\n")))],
    );
    let baz = foo.replace("foo line 2\n", "baz\n");
    let v2 = make_commit(&lab, &repo, &m1, C2, &[("baz.txt", Some(&baz))]);
    let m2 = make_commit(&lab, &repo, &m1, C3, &[("baz.txt", Some(&baz))]);
    assert!(
        git_merge(&lab, &repo, &m0, &v1, &m2).is_some(),
        "git: c1 conflicts once c2 lands"
    );
    publish_raw(&lab, C1, &v1);
    publish_raw(&lab, C2, &v2);
    assert!(
        conflict_partners(&lab, C1).contains(C2),
        "{:?}",
        conflicts_of(&lab, C1)
    );
}

// S9：目录分裂改名时 git 报冲突却不给冲突文件，照样算冲突，冲突挂在 git 消息里的路径（dir1）上。
#[test]
fn s9_split_directory_rename_is_a_conflict_on_the_directory() {
    let files: Vec<(String, String)> = ["a", "b", "c", "d"]
        .iter()
        .map(|n| (format!("dir1/{n}.txt"), lines(20, n)))
        .collect();
    let seed: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_str()))
        .collect();
    let (lab, repo, m0) = seeded("review-s9", &seed);
    let mut split: Vec<(String, Option<String>)> = vec![];
    for (i, (p, b)) in files.iter().enumerate() {
        let to = if i < 2 { "dir2" } else { "dir3" };
        split.push((p.clone(), None));
        split.push((p.replace("dir1", to), Some(b.clone())));
    }
    let split: Vec<(&str, Option<&str>)> = split
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_deref()))
        .collect();
    let v1 = make_commit(&lab, &repo, &m0, C1, &split);
    let v2 = make_commit(&lab, &repo, &m0, C2, &[("dir1/new.txt", Some("new\n"))]);
    publish_raw(&lab, C1, &v1);
    publish_raw(&lab, C2, &v2);
    assert_eq!(
        paths_with(&lab, C1, Some(C2)),
        ["dir1"],
        "{:?}",
        conflicts_of(&lab, C1)
    );

    // The same against main.
    let m1 = make_commit(&lab, &repo, &m0, C3, &split);
    move_main(&lab, &m1);
    assert_eq!(
        paths_with(&lab, C2, None),
        ["dir1"],
        "{:?}",
        conflicts_of(&lab, C2)
    );
}

// M4：主干在别处删掉或加上一个文件、目录还在时不可能有目录改名；各自在共享顶层目录下
// 加文件的改动和主干、彼此都不用合（两种模式；无库时由一个 git ls-tree 问目录在不在）。
#[test]
fn m4_main_deleting_elsewhere_in_a_shared_top_directory_needs_no_merges() {
    for main_deletes in [true, false] {
        let mut files: Vec<(String, String)> = (0..12)
            .map(|i| (format!("crates/pkg{i}/src/lib.rs"), format!("// {i}\n")))
            .collect();
        files.push(("crates/other/src/old.rs".into(), "old\n".into()));
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, b)| (p.as_str(), b.as_str()))
            .collect();
        let (lab, repo, m0) = seeded("review-m4", &refs);
        let m1 = if main_deletes {
            make_commit(&lab, &repo, &m0, C3, &[("crates/other/src/old.rs", None)])
        } else {
            make_commit(
                &lab,
                &repo,
                &m0,
                C3,
                &[("crates/other/src/added.rs", Some("a\n"))],
            )
        };
        move_main(&lab, &m1);
        for i in 0..12 {
            let id = format!("{:032x}", i + 0x100);
            let path = format!("crates/pkg{i}/src/new.rs");
            let v = make_commit(&lab, &repo, &m0, &id, &[(path.as_str(), Some("new\n"))]);
            publish_raw(&lab, &id, &v);
        }
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.execute("DELETE FROM merges", []).unwrap();
        db.execute("INSERT INTO stale(change_id) VALUES('')", [])
            .unwrap();
        drop(db);
        let mt = merge_trees_started(&lab, &repo, "t-m4", &["ls"]);
        assert_eq!(mt, 0, "main deletes: {main_deletes}");
        let n: i64 = rusqlite::Connection::open(lab.data().join("state.db"))
            .unwrap()
            .query_row("SELECT COUNT(*) FROM conflicts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }
}

#[path = "conflict_review/retry.rs"]
mod retry;
