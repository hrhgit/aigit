//! Staged-only content in the real index is part of the write check: automatic
//! following never overwrites it, a user sync carries it when the merge is
//! clean and refuses otherwise (docs/core/workdir.md "并入主干").
#[path = "follow_staged/inside.rs"]
mod inside;
#[path = "follow_staged/races.rs"]
mod races;

use crate::common::{self, LINES, Lab};
use std::fs;
use std::path::{Path, PathBuf};

fn head(lab: &Lab, dir: &Path) -> String {
    lab.git(dir, &["rev-parse", "HEAD"])
}

fn staged(lab: &Lab, dir: &Path, file: &str) -> String {
    lab.git(dir, &["show", &format!(":{file}")])
}

/// A stages `mine` on line `n` of f.txt, then puts the file back as HEAD has it.
fn stage_only(lab: &Lab, a: &Path, n: usize) {
    lab.set_line(a, "f.txt", n, "mine");
    lab.git(a, &["add", "f.txt"]);
    lab.write(a, "f.txt", LINES);
}

fn peer_lands(lab: &Lab, b: &Path, file: &str, n: usize) {
    lab.set_line(b, file, n, "peer");
    lab.quiet(b, &["land", "--no-wait"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
}

fn pending_sync(name: &str) -> (Lab, PathBuf, PathBuf) {
    let lab = Lab::new(name);
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    peer_lands(&lab, &b, "f.txt", 1);
    let gd = PathBuf::from(lab.git(&a, &["rev-parse", "--absolute-git-dir"]));
    (lab, a, gd)
}

fn index_info(lab: &Lab, dir: &Path, data: &[u8]) {
    use std::io::Write;
    use std::process::Stdio;
    let mut git = lab
        .command("git", dir)
        .args(["update-index", "-z", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    git.stdin.take().unwrap().write_all(data).unwrap();
    assert!(git.wait().unwrap().success());
}

fn unmerge_g(lab: &Lab, dir: &Path) {
    let base = lab.git(dir, &["rev-parse", "HEAD:g.txt"]);
    let mine = lab.git(dir, &["rev-parse", "HEAD:f.txt"]);
    let peer = lab.git(dir, &["rev-parse", "refs/aigit/main:f.txt"]);
    let zero = "0".repeat(base.len());
    let data = format!(
        "0 {zero}\tg.txt\0\
         100644 {base} 1\tg.txt\0\
         100644 {mine} 2\tg.txt\0\
         100644 {peer} 3\tg.txt\0"
    );
    index_info(lab, dir, data.as_bytes());
}

#[test]
fn unresolved_stages_stop_sync_before_any_write() {
    let (lab, a, gd) = pending_sync("unmerged-index");
    unmerge_g(&lab, &a);
    let stages = lab.git(&a, &["ls-files", "-u"]);
    assert_eq!(stages.lines().count(), 3);
    for command in ["sync", "abandon"] {
        let result = lab.run(&a, &[command], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(result.json["error"], "blocked", "{}", result.out);
        assert!(result.json["message"].as_str().unwrap().contains("g.txt"));
        assert_eq!(lab.git(&a, &["ls-files", "-u"]), stages);
        assert_eq!(lab.read(&a, "f.txt"), LINES);
        assert!(!gd.join("aigit-apply.json").exists());
    }
}

// These flags leave the entry's tree id unchanged. Treating that id alone as
// proof of an ordinary index would silently remove the user's protection.
#[test]
fn matching_tree_does_not_authorize_removing_index_flags() {
    let lab = Lab::new("index-protected-flags");
    let before = lab.main();
    let protected = ["--assume-unchanged", "--skip-worktree"].map(|flag| {
        let dir = lab.connect(&flag[2..]);
        lab.git(&dir, &["update-index", flag, "f.txt"]);
        let entry = lab.git(&dir, &["ls-files", "-v", "--stage", "f.txt"]);
        (dir, entry)
    });
    peer_lands(&lab, &lab.connect("peer"), "f.txt", 1);
    assert_ne!(lab.main(), before);
    for (dir, entry) in protected {
        assert_eq!(head(&lab, &dir), before);
        let result = lab.run(&dir, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(result.json["error"], "blocked", "{}", result.out);
        assert_eq!(
            lab.git(&dir, &["ls-files", "-v", "--stage", "f.txt"]),
            entry
        );
        assert_eq!(lab.read(&dir, "f.txt"), LINES);
    }
}

#[test]
fn checkout_and_sync_preserve_unrelated_modes_and_index_extensions() {
    let (lab, a, _) = pending_sync("index-extensions");
    for dir in [&a, &lab.repo()] {
        unmerge_g(&lab, dir);
        lab.git(dir, &["add", "g.txt"]);
        lab.git(dir, &["update-index", "--chmod=+x", "g.txt"]);
        lab.write(dir, "keep", "kept\n");
        lab.git(dir, &["add", "keep"]);
        lab.git(dir, &["update-index", "--assume-unchanged", "keep"]);
        lab.git(dir, &["update-index", "--split-index"]);
        let undo = lab.git(dir, &["ls-files", "--resolve-undo"]);
        assert_eq!(undo.lines().count(), 3);
        let index = PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("index");
        let sample = lab.root.join("mode");
        common::write_exec(&sample, "");
        let mode = fs::metadata(sample).unwrap().permissions();
        fs::set_permissions(&index, mode.clone()).unwrap();
        let flags = lab.git(dir, &["ls-files", "-v", "-s", "g.txt", "keep"]);
        assert!(
            flags.starts_with("H 100755") && flags.contains("\nh "),
            "{flags}"
        );
        if dir == &a {
            lab.quiet(dir, &["sync"]);
        } else {
            lab.git(dir, &["config", "aigit.follow", "true"]);
            lab.quiet(dir, &["queue", "run"]);
        }
        assert_eq!(head(&lab, dir), lab.main());
        assert_eq!(fs::metadata(index).unwrap().permissions(), mode);
        assert_eq!(lab.git(dir, &["ls-files", "--resolve-undo"]), undo);
        assert_eq!(
            lab.git(dir, &["ls-files", "-v", "-s", "g.txt", "keep"]),
            flags
        );
        assert!(
            !lab.git(dir, &["rev-parse", "--shared-index-path"])
                .is_empty()
        );
    }
}

#[test]
fn file_directory_swaps_protect_staged_parents_and_children() {
    for (arrives, staged_path) in [("dir", "dir/extra"), ("dir/extra", "dir")] {
        let lab = Lab::new("index-df");
        let (a, b) = (lab.connect("a"), lab.connect("b"));
        let before = head(&lab, &a);
        let oid = lab.git(&a, &["rev-parse", "HEAD:g.txt"]);
        index_info(
            &lab,
            &a,
            format!("100755 {oid}\t{staged_path}\0").as_bytes(),
        );
        lab.write(&b, arrives, "incoming\n");
        peer_lands(&lab, &b, "f.txt", 1);
        assert_eq!(head(&lab, &a), before);
        let st = lab.quiet(&a, &["status", "--no-plugins"]);
        assert_eq!(
            st["catch_up_blocked"],
            serde_json::json!([staged_path]),
            "{st}"
        );
        let sync = lab.run(&a, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        assert_eq!(sync.json["error"], "blocked", "{}", sync.out);
        assert_eq!(staged(&lab, &a, staged_path), "g");
        assert_eq!(lab.read(&a, "f.txt"), LINES);
        assert!(!a.join("dir").exists());
        lab.git(&a, &["reset", "-q", "--", staged_path]);
        lab.quiet(&a, &["sync"]);
        assert_eq!(lab.read(&a, arrives), "incoming\n");
        assert_eq!(lab.status(&a), "");
    }
}

#[test]
fn staged_rename_endpoints_block_and_siblings_do_not() {
    let lab = Lab::new("index-renames");
    let b = lab.connect("b");
    let before = lab.main();
    let paths = ["f.txt", "renamed", "renamed-sibling"];
    let checkouts = paths.map(|path| {
        let dir = lab.connect(&format!("a-{path}"));
        let oid = lab.git(&dir, &["rev-parse", "HEAD:g.txt"]);
        index_info(&lab, &dir, format!("100644 {oid}\t{path}\0").as_bytes());
        dir
    });
    fs::rename(b.join("f.txt"), b.join("renamed")).unwrap();
    lab.quiet(&b, &["land", "--no-wait"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    for (a, path) in checkouts.iter().zip(paths) {
        assert_eq!(staged(&lab, a, path), "g");
        if path == "renamed-sibling" {
            assert_eq!(head(&lab, a), lab.main());
            assert_eq!(lab.read(a, "renamed"), LINES);
        } else {
            assert_eq!(head(&lab, a), before);
            assert_eq!(lab.read(a, "f.txt"), LINES);
            assert!(!a.join("renamed").exists());
        }
    }
}

#[test]
fn staged_non_utf8_child_cannot_disappear_into_a_file() {
    let lab = Lab::new("index-raw-path");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let oid = lab.git(&a, &["rev-parse", "HEAD:g.txt"]);
    let mut data = format!("100644 {oid}\tdir/").into_bytes();
    data.extend_from_slice(b"\xff\0");
    index_info(&lab, &a, &data);
    let entries = || {
        lab.command("git", &a)
            .args(["ls-files", "-s", "-z", "dir"])
            .output()
            .unwrap()
            .stdout
    };
    let staged_before = entries();
    assert!(staged_before.contains(&0xff));
    peer_lands(&lab, &b, "f.txt", 1);
    lab.quiet(&a, &["sync"]);
    assert_eq!(entries(), staged_before);
    lab.write(&b, "dir", "incoming\n");
    lab.quiet(&b, &["land"]);
    let result = lab.run(&a, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(result.json["error"], "path", "{}", result.out);
    assert_eq!(entries(), staged_before);
    assert!(!a.join("dir").exists());
}

#[test]
fn large_literal_path_set_survives_forward_and_undo() {
    let lab = Lab::new("index-argv");
    lab.no_follow();
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let prefix = "a".repeat(124);
    for n in 0..320 {
        lab.write(&b, &format!("tree/{prefix} [{n}]"), "incoming\n");
    }
    let before = head(&lab, &a);
    lab.quiet(&b, &["land"]);
    let crash = lab.run(
        &a,
        &["sync"],
        &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_FAILPOINT", "merge_index")],
        None,
    );
    assert_eq!(crash.code, 86, "{}", crash.out);
    assert_eq!(lab.git(&a, &["ls-files", "tree"]).lines().count(), 320);
    lab.quiet(&a, &["publish"]);
    assert_eq!(head(&lab, &a), before);
    assert_eq!(lab.status(&a), "");
    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.status(&a), "");
}

#[test]
fn abandon_cannot_undo_an_intent_as_a_staged_empty_blob() {
    let (lab, a, _) = pending_sync("index-intent");
    lab.write(&a, "intent", "pending\n");
    lab.git(&a, &["add", "-N", "intent"]);
    let result = lab.run(&a, &["abandon"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(result.json["error"], "blocked", "{}", result.out);
    assert_eq!(lab.read(&a, "f.txt"), LINES);
    assert_eq!(lab.read(&a, "intent"), "pending\n");
    assert_eq!(lab.status(&a), " A intent");
}

// HEAD = base, index = mine, file = base, peer arrives on the same path:
// automatic following stops before writing; HEAD, index and file stay. The
// status names the file and says to run `aigit sync`, which carries the staged
// difference onto the new HEAD.
#[test]
fn auto_follow_keeps_staged_only_content_then_sync_carries_it() {
    let lab = Lab::new("staged-only-follow");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    stage_only(&lab, &a, 3);
    let (h0, idx0) = (head(&lab, &a), staged(&lab, &a, "f.txt"));
    peer_lands(&lab, &b, "f.txt", 1);
    for _ in 0..2 {
        lab.quiet(&lab.repo(), &["queue", "run"]);
        assert_eq!(head(&lab, &a), h0);
        assert_eq!(staged(&lab, &a, "f.txt"), idx0);
        assert_eq!(lab.read(&a, "f.txt"), LINES);
    }
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["catch_up_blocked"], serde_json::json!(["f.txt"]), "{st}");
    assert_eq!(st["catch_up_blocked_uncommitted"], true, "{st}");
    let said = lab.text(&a, &["status", "--no-plugins"]);
    assert!(
        said.contains("f.txt") && said.contains("aigit sync"),
        "{said}"
    );

    lab.quiet(&a, &["sync"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    let carried = staged(&lab, &a, "f.txt");
    let lines: Vec<&str> = carried.lines().collect();
    assert_eq!((lines[0], lines[2]), ("peer", "mine"), "{carried}");
}

// Once the staged content is taken back, the next landing is followed as usual.
#[test]
fn auto_follow_resumes_after_unstaging() {
    let lab = Lab::new("staged-only-unstaged");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    stage_only(&lab, &a, 3);
    peer_lands(&lab, &b, "f.txt", 1);
    assert_eq!(lab.line(&a, "f.txt", 1), "1");
    lab.git(&a, &["reset", "-q", "--", "f.txt"]);
    lab.write(&b, "h.txt", "peer-h\n");
    lab.quiet(&b, &["land", "--no-wait"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    assert_eq!(lab.read(&a, "h.txt"), "peer-h\n");
    assert_eq!(lab.git(&a, &["status", "--porcelain"]), "");
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["catch_up_blocked"], serde_json::json!([]), "{st}");
}

// Control: staged content on an unrelated path does not stop following and stays.
#[test]
fn auto_follow_keeps_unrelated_staged_entry() {
    let lab = Lab::new("staged-unrelated-follow");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    lab.write(&a, "g.txt", "staged-g\n");
    lab.git(&a, &["add", "g.txt"]);
    lab.write(&a, "g.txt", "g\n");
    peer_lands(&lab, &b, "f.txt", 1);
    assert_eq!(head(&lab, &a), lab.main());
    assert_eq!(lab.line(&a, "f.txt", 1), "peer");
    assert_eq!(staged(&lab, &a, "f.txt").lines().next(), Some("peer"));
    assert_eq!(staged(&lab, &a, "g.txt"), "staged-g");
    assert_eq!(lab.read(&a, "g.txt"), "g\n");
}

// Control: a worktree-only edit on the same file still stops following as before.
#[test]
fn auto_follow_still_stops_for_worktree_edit() {
    let lab = Lab::new("worktree-edit-follow");
    let (a, b) = (lab.connect("a"), lab.connect("b"));
    let h0 = head(&lab, &a);
    lab.set_line(&a, "f.txt", 5, "mine-wt");
    peer_lands(&lab, &b, "f.txt", 1);
    assert_eq!(head(&lab, &a), h0);
    assert_eq!(lab.line(&a, "f.txt", 1), "1");
    assert_eq!(lab.line(&a, "f.txt", 5), "mine-wt");
    let st = lab.quiet(&a, &["status", "--no-plugins"]);
    assert_eq!(st["catch_up_blocked"], serde_json::json!(["f.txt"]), "{st}");
}

// User sync: staged changes on other lines are carried onto the new HEAD;
// staged changes on the very line peer changed are refused with nothing written.
#[test]
fn user_sync_carries_clean_staged_difference_and_refuses_overlap() {
    for overlap in [false, true] {
        let lab = Lab::new(if overlap {
            "staged-sync-overlap"
        } else {
            "staged-sync-carry"
        });
        lab.no_follow();
        let (a, b) = (lab.connect("a"), lab.connect("b"));
        stage_only(&lab, &a, if overlap { 1 } else { 3 });
        let (h0, idx0) = (head(&lab, &a), staged(&lab, &a, "f.txt"));
        peer_lands(&lab, &b, "f.txt", 1);
        let r = lab.run(&a, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        if overlap {
            assert_eq!(r.code, 1, "{} {}", r.out, r.err);
            assert_eq!(r.json["error"], "blocked", "{}", r.out);
            assert!(r.json["message"].as_str().unwrap().contains("f.txt"));
            assert_eq!(head(&lab, &a), h0);
            assert_eq!(staged(&lab, &a, "f.txt"), idx0);
            assert_eq!(lab.read(&a, "f.txt"), LINES);
            continue;
        }
        assert_eq!(r.code, 0, "{} {}", r.out, r.err);
        assert_eq!(head(&lab, &a), lab.main());
        assert_eq!(lab.line(&a, "f.txt", 1), "peer");
        let carried = staged(&lab, &a, "f.txt");
        let lines: Vec<&str> = carried.lines().collect();
        assert_eq!((lines[0], lines[2]), ("peer", "mine"), "{carried}");
    }
}
