//! The same commands, with the git library and with one git per question
//! (`AIGIT_NO_LIB`), leave the same files, indexes and history: what the
//! library does in the process instead of a git (the tree of the
//! directory's own index, docs/core/performance/write-tree.md) changes nothing.
//! docs/core/acceptance/README.md #25.
mod common;

use common::{Lab, MAIN, landed, strings};
use std::fs;
use std::path::Path;
use std::process::Command;

/// Everything below `dir` but `.git`, path and contents, sorted.
fn files(dir: &Path, at: &str, out: &mut Vec<String>) {
    let mut names: Vec<_> = fs::read_dir(dir.join(at))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    for name in names {
        let path = if at.is_empty() {
            name.clone()
        } else {
            format!("{at}/{name}")
        };
        if path == ".git" {
            continue;
        }
        let meta = fs::symlink_metadata(dir.join(&path)).unwrap();
        if meta.is_dir() {
            files(dir, &path, out);
        } else {
            let text = fs::read(dir.join(&path)).unwrap();
            out.push(format!("{path}: {}", String::from_utf8_lossy(&text)));
        }
    }
}

/// Ids made at a given time differ from one run to the other; trees do not.
fn without_ids(text: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    for c in text.chars().chain(['\n']) {
        if c.is_ascii_hexdigit() {
            run.push(c);
            continue;
        }
        let short_marker_id = run.len() == 8 && out.ends_with('(') && c == ')';
        out += if run.len() >= 12 || short_marker_id {
            "<id>"
        } else {
            &run
        };
        run.clear();
        out.push(c);
    }
    out.pop();
    out
}

/// Scrub blob hashes of files whose working content carries a commit-id conflict marker.
fn scrub_conflict_blob(ls_files: &str, path: &str) -> String {
    let suffix = format!("\t{path}");
    ls_files
        .lines()
        .map(|line| {
            if line.ends_with(&suffix) {
                let mut parts = line.splitn(3, ' ');
                if let (Some(mode), Some(_oid), Some(rest)) =
                    (parts.next(), parts.next(), parts.next())
                {
                    return format!("{mode} <id> {rest}");
                }
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What can be seen of a directory: its files, git's index, the
/// directory's own index, and its history as trees and messages.
fn look(lab: &Lab, dir: &Path, step: &str) -> String {
    let name = dir.file_name().unwrap().to_string_lossy();
    let mut seen = vec![format!("== {step} {name}")];
    let mut found = vec![];
    files(dir, "", &mut found);
    // Conflict markers name commits.
    seen.extend(found.iter().map(|f| without_ids(f)));
    seen.push(lab.git(dir, &["ls-files", "-s"]));
    let gitdir = lab.git(dir, &["rev-parse", "--absolute-git-dir"]);
    let own = Path::new(&gitdir).join("aigit-index");
    if own.is_file() {
        let out = Command::new("git")
            .args(["ls-files", "-s"])
            .current_dir(dir)
            .env("GIT_INDEX_FILE", &own)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &lab.root)
            .output()
            .unwrap();
        assert!(out.status.success());
        let own_ls = String::from_utf8_lossy(&out.stdout).into_owned();
        seen.push(if step == "conflict" {
            scrub_conflict_blob(&own_ls, "f.txt")
        } else {
            own_ls
        });
    }
    let history = ["log", "--graph", "--format=%T %s%n%b", "HEAD"];
    seen.push(without_ids(&lab.git(dir, &history)));
    seen.join("\n")
}

/// A scene that goes through every way the files and the indexes change:
/// a full and a named `publish`, `land`, `sync` that brings main in, a
/// directory with commits of its own, a file newly ignored, a conflict
/// resolved with `merge`.
fn scene(off: bool) -> Vec<String> {
    let mut lab = Lab::new(if off { "index-nolib" } else { "index-lib" });
    if off {
        lab.env.push(("AIGIT_NO_LIB".into(), "1".into()));
    }
    lab.no_follow();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    let mut seen = vec![];
    let mut look_all = |lab: &Lab, step: &str| {
        for dir in [&w1, &w2] {
            seen.push(look(lab, dir, step));
        }
        let main = ["log", "--graph", "--format=%T %s%n%b", MAIN];
        seen.push(without_ids(&lab.git(&lab.repo(), &main)));
    };

    for (path, text) in [
        ("d/e/new.txt", "new\n"),
        ("a.txt", "a\n"),
        ("a-b", "a-b\n"),
        ("a/inner.txt", "inner\n"),
        ("目录/文件 名.txt", "名\n"),
    ] {
        lab.write(&w1, path, text);
    }
    fs::remove_file(w1.join("g.txt")).unwrap();
    lab.ok(&w1, &["publish"]);
    look_all(&lab, "published");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--path", "f.txt"]);
    look_all(&lab, "published a path");
    assert!(landed(&lab.ok(&w1, &["land", "-m", "w1 一"])));
    lab.settle();
    look_all(&lab, "landed");

    // Commits of its own, then main brought in: the two histories are joined.
    lab.write(&w2, "w2/own.txt", "own\n");
    lab.git(&w2, &["add", "-A"]);
    lab.git(&w2, &["commit", "-q", "-m", "w2 own"]);
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.ok(&w2, &["sync"]);
    look_all(&lab, "synced");

    // A file recorded, then ignored: it leaves the directory's own index.
    lab.write(&w2, "build/out.o", "built\n");
    lab.ok(&w2, &["publish"]);
    lab.write(&w2, ".gitignore", "build/\n");
    lab.ok(&w2, &["publish"]);
    look_all(&lab, "ignored");

    // Both change the same line: one lands, the other resolves and lands.
    lab.set_line(&w1, "f.txt", 5, "five by w1");
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.set_line(&w2, "f.txt", 5, "five by w2");
    let r = lab.run(&w2, &["land"], &[], None);
    assert_eq!(r.json["error"], "conflict", "{} {}", r.out, r.err);
    let st = lab.ok(&w2, &["merge"]);
    assert_eq!(strings(&st["unresolved"]), ["f.txt"]);
    look_all(&lab, "conflict");
    let resolved = lab.read(&w1, "f.txt").replace("five by w1", "five by both");
    lab.write(&w2, "f.txt", &resolved);
    assert!(landed(&lab.ok(&w2, &["land"])));
    lab.settle();
    lab.ok(&w1, &["sync"]);
    look_all(&lab, "resolved");
    seen
}

// 同一串命令，开着 git 库和关着（每个问题起一个 git）各跑一遍：文件、git 的索引、
// 目录自己的索引、历史（树和说明）全都一样。
#[test]
fn the_library_and_one_git_per_question_leave_the_same() {
    let with = scene(false);
    let without = scene(true);
    assert_eq!(with.len(), without.len());
    for (a, b) in with.iter().zip(&without) {
        assert_eq!(a, b);
    }
}
