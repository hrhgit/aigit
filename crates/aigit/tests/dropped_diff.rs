//! Differential tests for `dropped::on_main` and `dropped::carried_in` (#2):
//! the fast path must agree with `git merge-tree` (`AIGIT_NO_LIB=1`) across
//! text, binary, symlink, executable, submodule, directory-rename, 1-to-2
//! rename, D/F replacement, and `merge.renormalize` scenarios.
mod common;

use common::Lab;
use std::path::Path;
use std::process::{Command, Stdio};

fn dropped_count(lab: &Lab) -> i64 {
    rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM dropped", [], |r| r.get(0))
        .unwrap()
}

fn carried_len(lab: &Lab, dir: &Path) -> usize {
    lab.ok(dir, &["status", "--no-plugins"])["carried"]
        .as_array()
        .unwrap()
        .len()
}

/// Build a tree from `(mode, bytes_or_commit_oid, path)` entries on a scratch
/// index so we can test binary, symlink (`120000`), executable (`100755`),
/// and submodule (`160000`) entries uniformly across platforms.
fn make_tree(lab: &Lab, repo: &Path, seed: &str, entries: &[(&str, Vec<u8>, &str)]) -> String {
    let idx = lab.root.join("scratch-index");
    let _ = std::fs::remove_file(&idx);
    let idx_str = idx.to_str().unwrap();
    let run_git = |args: &[&str], stdin: Option<&[u8]>| -> String {
        let mut c = Command::new("git");
        c.current_dir(repo)
            .args(args)
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_INDEX_FILE", idx_str)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin.is_some() {
            c.stdin(Stdio::piped());
        } else {
            c.stdin(Stdio::null());
        }
        let mut child = c.spawn().unwrap();
        if let Some(bytes) = stdin {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(bytes).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["read-tree", "--empty"], None);
    for (mode, data, path) in entries {
        let oid = if *mode == "160000" {
            if data.is_empty() {
                seed.to_string()
            } else {
                std::str::from_utf8(data).unwrap().to_string()
            }
        } else {
            run_git(&["hash-object", "-w", "--stdin"], Some(data.as_slice()))
        };
        run_git(
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{oid},{path}"),
            ],
            None,
        );
    }
    let tree = run_git(&["write-tree"], None);
    let _ = std::fs::remove_file(&idx);
    tree
}

fn commit_tree(lab: &Lab, repo: &Path, tree: &str, parent: &str, msg: &str) -> String {
    let mut c = Command::new("git");
    c.current_dir(repo)
        .args(["commit-tree", tree, "-p", parent])
        .env("HOME", &lab.root)
        .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = c.spawn().unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(msg.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "commit-tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Case {
    name: &'static str,
    cfg: &'static [(&'static str, &'static str)],
    base: Vec<(&'static str, Vec<u8>, &'static str)>,
    landing: Vec<(&'static str, Vec<u8>, &'static str)>,
    new_main: Vec<(&'static str, Vec<u8>, &'static str)>,
    carrier_head: Vec<(&'static str, Vec<u8>, &'static str)>,
    expect_dropped: i64,
    expect_carried: usize,
}

fn run_case(case: &Case, no_lib: bool) -> (i64, usize) {
    let mut lab = Lab::new(&format!(
        "drop-diff-{}-{}",
        case.name,
        if no_lib { "nolib" } else { "gix" }
    ));
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    if no_lib {
        lab.env.push(("AIGIT_NO_LIB".into(), "1".into()));
    }
    let repo = lab.repo();
    lab.no_follow();
    for &(k, v) in case.cfg {
        if v.is_empty() {
            // Valueless implicit config key (e.g. `[merge]\n\trenormalize`).
            let cfg_path = repo.join(".git/config");
            let mut txt = std::fs::read_to_string(&cfg_path).unwrap();
            let (sec, key) = k.split_once('.').unwrap();
            txt.push_str(&format!("\n[{sec}]\n\t{key}\n"));
            std::fs::write(&cfg_path, txt).unwrap();
        } else {
            lab.git(&repo, &["config", k, v]);
        }
    }

    let seed = lab.main();
    let t_base = make_tree(&lab, &repo, &seed, &case.base);
    let c_base = commit_tree(&lab, &repo, &t_base, &seed, "base\n");
    lab.git(&repo, &["update-ref", "refs/aigit/main", &c_base]);
    lab.git(&repo, &["reset", "-q", "--hard", &c_base]);
    lab.quiet(&repo, &["ls"]);

    // Synthesize a landed commit on `refs/aigit/main` with Aigit trailers so
    // even submodule (`160000`) and symlink entries are recorded as landings.
    let change = "11112222333344445555666677778888";
    let t_land = make_tree(&lab, &repo, &seed, &case.landing);
    let v_commit = commit_tree(
        &lab,
        &repo,
        &t_land,
        &c_base,
        &format!("v1\n\nAigit-Change: {change}\n"),
    );
    let pub_run = lab.request(serde_json::json!({
        "op": "publish",
        "change": change,
        "commit": v_commit,
        "base": c_base,
        "title": "v1",
    }));
    if pub_run.code != 0 {
        // `publish` rejects submodule (`160000`) edits; seed `versions` directly
        // so `dropped` parity is still exercised on submodule trees.
        assert_eq!(
            pub_run.json["error"].as_str(),
            Some("submodule"),
            "{}: unexpected publish error: {}",
            case.name,
            pub_run.out
        );
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        db.execute(
            "INSERT OR IGNORE INTO changes(id, title, name, state, created)
             VALUES(?1, 'v1', 'aigit', 'open', 1)",
            [change],
        )
        .unwrap();
        db.execute(
            "INSERT OR IGNORE INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created)
             VALUES(?1, ?2, 1, ?3, ?4, 'aigit', 'aigit@example.com', 'v1', '[]', 1)",
            rusqlite::params![v_commit, change, t_land, c_base],
        )
        .unwrap();
    }
    // Only a version the center has counts as a landing (docs/core/storage.md):
    // put it in directly, as `publish` refuses submodule versions.
    let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
    db.execute(
        "INSERT INTO changes(id, title, name, created) VALUES (?1, 'v1', 'd', 0)",
        [change],
    )
    .unwrap();
    db.execute(
        "INSERT INTO versions(commit_sha, change_id, seq, tree, base, name, email, title, labels, created)
         VALUES (?1, ?2, 1, ?3, ?4, 't', 't@t', 'v1', '[]', 0)",
        [v_commit.as_str(), change, t_land.as_str(), c_base.as_str()],
    )
    .unwrap();
    drop(db);
    let c_land = commit_tree(
        &lab,
        &repo,
        &t_land,
        &c_base,
        &format!("land\n\nAigit-Change: {change}\nAigit-Version: {v_commit}\n"),
    );
    lab.git(&repo, &["update-ref", "refs/aigit/main", &c_land]);
    lab.git(&repo, &["reset", "-q", "--hard", &c_land]);
    lab.quiet(&repo, &["ls"]);

    // Carrier worktree descends from `c_land` and transitions to `carrier_head`.
    let w2 = lab.connect("w2");
    let t_carry = make_tree(&lab, &repo, &seed, &case.carrier_head);
    let c_carry = commit_tree(&lab, &repo, &t_carry, &c_land, "carrier head\n");
    lab.git(&w2, &["reset", "-q", "--hard", &c_carry]);

    // Reset main back to `c_base` so `c_land` becomes a dropped landing.
    lab.git(&repo, &["update-ref", "refs/aigit/main", &c_base]);
    lab.git(&repo, &["reset", "-q", "--hard", &c_base]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        dropped_count(&lab),
        1,
        "{}: dropped must be recorded",
        case.name
    );

    // Advance main from `c_base` to `new_main` and clear `merges` so cold path runs.
    let t_new = make_tree(&lab, &repo, &seed, &case.new_main);
    let c_new = commit_tree(&lab, &repo, &t_new, &c_base, "new main\n");
    lab.git(&repo, &["update-ref", "refs/aigit/main", &c_new]);
    lab.git(&repo, &["reset", "-q", "--hard", &c_new]);
    rusqlite::Connection::open(lab.data().join("state.db"))
        .unwrap()
        .execute("DELETE FROM merges", [])
        .unwrap();
    lab.quiet(&repo, &["ls"]);

    let d_after = dropped_count(&lab);
    let c_after = carried_len(&lab, &w2);
    (d_after, c_after)
}

fn f(path: &'static str, text: &str) -> (&'static str, Vec<u8>, &'static str) {
    ("100644", text.as_bytes().to_vec(), path)
}

fn bin(path: &'static str, bytes: &[u8]) -> (&'static str, Vec<u8>, &'static str) {
    ("100644", bytes.to_vec(), path)
}

fn sym(path: &'static str, target: &str) -> (&'static str, Vec<u8>, &'static str) {
    ("120000", target.as_bytes().to_vec(), path)
}

fn exec(path: &'static str, text: &str) -> (&'static str, Vec<u8>, &'static str) {
    ("100755", text.as_bytes().to_vec(), path)
}

fn submod(path: &'static str) -> (&'static str, Vec<u8>, &'static str) {
    ("160000", vec![], path)
}

fn check_cases(cases: &[Case]) {
    for case in cases {
        let gix = run_case(case, false);
        let nolib = run_case(case, true);
        assert_eq!(
            gix, nolib,
            "case `{}` diverged: gix={gix:?} vs nolib={nolib:?}",
            case.name
        );
        assert_eq!(
            gix,
            (case.expect_dropped, case.expect_carried),
            "case `{}` unexpected result: got {gix:?}",
            case.name
        );
    }
}

#[test]
fn dropped_diff_text_and_renames() {
    let body = (0..10).map(|i| format!("line-{i}\n")).collect::<String>();
    let body_mod = format!("{body}edited\n");
    check_cases(&[
        // 1. Delete vs rename (text): on_main must keep dropped (false), carried stays 1.
        Case {
            name: "text-del-vs-rename",
            cfg: &[],
            base: vec![f("f.txt", &body), f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n")],
            new_main: vec![f("g.txt", &body), f("keep.txt", "k\n")],
            carrier_head: vec![f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 2. 1-to-2 rename conflict: L renames f->q+edit; main renames f->a and adds identical q.
        Case {
            name: "rename-1to2",
            cfg: &[],
            base: vec![f("f.txt", &body), f("keep.txt", "k\n")],
            landing: vec![f("q.txt", &body_mod), f("keep.txt", "k\n")],
            new_main: vec![
                f("a.txt", &body),
                f("q.txt", &body_mod),
                f("keep.txt", "k\n"),
            ],
            carrier_head: vec![f("q.txt", &body_mod), f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 3. Add then carrier renames added file: carried_in must be true (carried=1).
        Case {
            name: "add-then-carrier-rename",
            cfg: &[],
            base: vec![f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n"), f("added.txt", &body)],
            new_main: vec![f("keep.txt", "k\n"), f("other.txt", "o\n")],
            carrier_head: vec![f("keep.txt", "k\n"), f("moved.txt", &body)],
            expect_dropped: 1,
            expect_carried: 1,
        },
    ]);
}

#[test]
fn dropped_diff_directory_renames() {
    let body = (0..10).map(|i| format!("line-{i}\n")).collect::<String>();
    check_cases(&[
        // 4. Directory rename + delete inside dir: L deletes dir1/a; main moves dir1 -> dir2.
        Case {
            name: "dir-rename-vs-del",
            cfg: &[],
            base: vec![
                f("dir1/a.txt", &body),
                f("dir1/b.txt", "b\n"),
                f("keep.txt", "k\n"),
            ],
            landing: vec![f("dir1/b.txt", "b\n"), f("keep.txt", "k\n")],
            new_main: vec![
                f("dir2/a.txt", &body),
                f("dir2/b.txt", "b\n"),
                f("keep.txt", "k\n"),
            ],
            carrier_head: vec![f("dir1/b.txt", "b\n"), f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 5. Directory rename + add then carrier renames parent dir: carried_in must be true.
        Case {
            name: "dir-rename-carrier-add",
            cfg: &[],
            base: vec![f("dir1/a.txt", "a\n"), f("dir1/b.txt", "b\n")],
            landing: vec![
                f("dir1/a.txt", "a\n"),
                f("dir1/b.txt", "b\n"),
                f("dir1/added.txt", &body),
            ],
            new_main: vec![
                f("dir1/a.txt", "a\n"),
                f("dir1/b.txt", "b\n"),
                f("u.txt", "u\n"),
            ],
            carrier_head: vec![
                f("dir2/a.txt", "a\n"),
                f("dir2/b.txt", "b\n"),
                f("dir2/added.txt", &body),
            ],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 6. merge.directoryRenames=true forward (on_main): L adds sub/c; main moves sub->sub2 + same sub2/c -> resolved!
        Case {
            name: "dir-rename-true-on-main",
            cfg: &[("merge.directoryRenames", "true")],
            base: vec![f("sub/a.txt", "a\n"), f("sub/b.txt", "b\n")],
            landing: vec![
                f("sub/a.txt", "a\n"),
                f("sub/b.txt", "b\n"),
                f("sub/c.txt", &body),
            ],
            new_main: vec![
                f("sub2/a.txt", "a\n"),
                f("sub2/b.txt", "b\n"),
                f("sub2/c.txt", &body),
            ],
            carrier_head: vec![
                f("sub/a.txt", "a\n"),
                f("sub/b.txt", "b\n"),
                f("sub/c.txt", &body),
            ],
            expect_dropped: 0,
            expect_carried: 0,
        },
        // 7. merge.directoryRenames=true reverse (carried_in): L deletes sub/c; carrier moves sub->sub2 and restores sub2/c -> not carried!
        Case {
            name: "dir-rename-true-carried",
            cfg: &[("merge.directoryRenames", "true")],
            base: vec![
                f("sub/a.txt", "a\n"),
                f("sub/b.txt", "b\n"),
                f("sub/c.txt", &body),
            ],
            landing: vec![f("sub/a.txt", "a\n"), f("sub/b.txt", "b\n")],
            new_main: vec![
                f("sub/a.txt", "a\n"),
                f("sub/b.txt", "b\n"),
                f("sub/c.txt", &body),
                f("u.txt", "u\n"),
            ],
            carrier_head: vec![
                f("sub2/a.txt", "a\n"),
                f("sub2/b.txt", "b\n"),
                f("sub2/c.txt", &body),
            ],
            expect_dropped: 1,
            expect_carried: 0,
        },
    ]);
}

#[test]
fn dropped_diff_binary_symlink_exec_and_submodule() {
    let body = (0..10).map(|i| format!("line-{i}\n")).collect::<String>();
    let bin_bytes: Vec<u8> = (0u8..120).map(|i| i.wrapping_mul(3)).collect();
    check_cases(&[
        // 8. Binary delete vs rename (on_main).
        Case {
            name: "bin-del-vs-rename",
            cfg: &[],
            base: vec![bin("img.bin", &bin_bytes), f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n")],
            new_main: vec![bin("moved.bin", &bin_bytes), f("keep.txt", "k\n")],
            carrier_head: vec![f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 9. Binary add then carrier rename (carried_in).
        Case {
            name: "bin-add-carrier-rename",
            cfg: &[],
            base: vec![f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n"), bin("img.bin", &bin_bytes)],
            new_main: vec![f("keep.txt", "k\n"), f("u.txt", "u\n")],
            carrier_head: vec![f("keep.txt", "k\n"), bin("moved.bin", &bin_bytes)],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 10. Symlink (120000) delete vs rename.
        Case {
            name: "symlink-del-vs-rename",
            cfg: &[],
            base: vec![sym("lnk", "some/target/path"), f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n")],
            new_main: vec![sym("lnk2", "some/target/path"), f("keep.txt", "k\n")],
            carrier_head: vec![f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 11. Symlink add then carrier rename.
        Case {
            name: "symlink-add-carrier-rename",
            cfg: &[],
            base: vec![f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n"), sym("lnk", "some/target/path")],
            new_main: vec![f("keep.txt", "k\n"), f("u.txt", "u\n")],
            carrier_head: vec![f("keep.txt", "k\n"), sym("lnk2", "some/target/path")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 12. Executable (100755) delete vs rename.
        Case {
            name: "exec-del-vs-rename",
            cfg: &[],
            base: vec![exec("run.sh", &body), f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n")],
            new_main: vec![exec("run2.sh", &body), f("keep.txt", "k\n")],
            carrier_head: vec![f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 13. Submodule (160000) delete vs rename.
        Case {
            name: "submod-del-vs-rename",
            cfg: &[],
            base: vec![submod("mods/a"), f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n")],
            new_main: vec![submod("mods/b"), f("keep.txt", "k\n")],
            carrier_head: vec![f("keep.txt", "k\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 14. Submodule add then carrier rename.
        Case {
            name: "submod-add-carrier-rename",
            cfg: &[],
            base: vec![f("keep.txt", "k\n")],
            landing: vec![f("keep.txt", "k\n"), submod("mods/a")],
            new_main: vec![f("keep.txt", "k\n"), f("u.txt", "u\n")],
            carrier_head: vec![f("keep.txt", "k\n"), submod("mods/b")],
            expect_dropped: 1,
            expect_carried: 1,
        },
    ]);
}

#[test]
fn dropped_diff_renormalize_and_df_replace() {
    check_cases(&[
        // 15. merge.renormalize=true (valueless implicit key): CRLF->LF change not yet on main.
        Case {
            name: "renormalize-crlf-pending",
            cfg: &[("merge.renormalize", "")],
            base: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"a\r\nb\r\n"),
                f("u.txt", "0\n"),
            ],
            landing: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"a\nb\n"),
                f("u.txt", "0\n"),
            ],
            new_main: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"a\r\nb\r\n"),
                f("u.txt", "1\n"),
            ],
            carrier_head: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"a\nb\n"),
                f("u.txt", "2\n"),
            ],
            expect_dropped: 1,
            expect_carried: 1,
        },
        // 16. merge.renormalize=true: main has same edit with normalized LF -> resolved!
        Case {
            name: "renormalize-crlf-resolved",
            cfg: &[("merge.renormalize", "true")],
            base: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"a\r\nb\r\n"),
                f("u.txt", "0\n"),
            ],
            landing: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"A\r\nb\r\n"),
                f("u.txt", "0\n"),
            ],
            new_main: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"A\nb\n"),
                f("u.txt", "1\n"),
            ],
            carrier_head: vec![
                f(".gitattributes", "* text=auto\n"),
                bin("f.txt", b"A\r\nb\r\n"),
                f("u.txt", "2\n"),
            ],
            expect_dropped: 0,
            expect_carried: 0,
        },
        // 17. D/F replacement: L replaces file `p` with `p/x.txt`; main keeps `p` + unrelated edit.
        Case {
            name: "df-replace",
            cfg: &[],
            base: vec![f("p", "old\n"), f("u.txt", "0\n")],
            landing: vec![f("p/x.txt", "inside\n"), f("u.txt", "0\n")],
            new_main: vec![f("p", "old\n"), f("u.txt", "1\n")],
            carrier_head: vec![f("p/x.txt", "inside\n"), f("u.txt", "2\n")],
            expect_dropped: 1,
            expect_carried: 1,
        },
    ]);
}
