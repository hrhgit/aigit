//! What plugins wrote on main's commits, shown by `status`
//! (docs/core/acceptance/README.md #156).
mod common;

use common::Lab;
use std::fs;

fn land(lab: &Lab, name: &str, n: usize, text: &str) -> String {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", n, text);
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
    lab.settle();
    lab.main()
}

fn note(lab: &Lab, commit: &str, text: &str) {
    lab.git(
        &lab.repo(),
        &["notes", "--ref=aigit", "append", "-m", text, commit],
    );
}

#[test]
fn status_shows_the_newest_note_on_main() {
    let lab = Lab::new("notes");
    let first = land(&lab, "w1", 2, "two");
    let second = land(&lab, "w2", 8, "eight");
    let w = lab.connect("w3");
    assert!(lab.ok(&w, &["status"])["main_note"].is_null());

    // A note further back is shown, with how far main has gone past it.
    note(&lab, &first, "tests: pass");
    let r = lab.ok(&w, &["status"]);
    assert_eq!(r["main_note"]["commit"], first.as_str(), "{r}");
    assert_eq!(r["main_note"]["behind"], 1);
    assert_eq!(r["main_note"]["text"], "tests: pass");

    note(&lab, &second, "tests: fail\nin f.txt");
    let r = lab.ok(&w, &["status"]);
    assert_eq!(r["main_note"]["commit"], second.as_str(), "{r}");
    assert_eq!(r["main_note"]["behind"], 0);
    assert_eq!(r["main_note"]["text"], "tests: fail\nin f.txt");
    let said = lab.text(&w, &["status"]);
    assert!(said.contains("tests: fail"), "{said}");
}

#[test]
fn with_no_notes_status_asks_git_nothing_about_them() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return; // without the library every look at a ref is a git
    }
    let lab = Lab::new("quiet-refs");
    land(&lab, "w1", 2, "two");
    let w = lab.connect("w2");
    let trace = lab.root.join("trace");
    fs::create_dir_all(&trace).unwrap();
    let traced = [
        ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ("AIGIT_NO_RUNNER", "1"),
    ];
    let r = lab.run(&w, &["status"], &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let mut started = String::new();
    for file in fs::read_dir(&trace).unwrap() {
        started += &fs::read_to_string(file.unwrap().path()).unwrap();
    }
    assert!(!started.contains("refs/notes/aigit"), "{started}");
}

#[test]
fn notes_kept_elsewhere_are_not_shown() {
    let lab = Lab::new("notes-other");
    let first = land(&lab, "w1", 2, "two");
    lab.git(
        &lab.repo(),
        &["notes", "add", "-m", "someone's own", &first],
    );
    note(&lab, &format!("{first}~1"), "ours");
    let w = lab.connect("w2");
    let r = lab.ok(&w, &["status"]);
    assert_eq!(r["main_note"]["text"], "ours", "{r}");
    assert_eq!(r["main_note"]["behind"], 1);
}

// note 里可以有任何字符（这里是 0x1e）：原样给出。
#[test]
fn a_note_is_shown_whole() {
    let lab = Lab::new("notes-whole");
    let first = land(&lab, "w1", 2, "two");
    note(&lab, &first, "left\u{1e}right");
    let w = lab.connect("w2");
    let r = lab.ok(&w, &["status"]);
    assert_eq!(r["main_note"]["text"], "left\u{1e}right", "{r}");
}

// 只看主干最近 50 个提交：49 个之前的说明看得到，50 个之前的看不到。
#[test]
fn notes_are_looked_for_fifty_commits_back() {
    let lab = Lab::new("notes-far");
    let first = land(&lab, "w1", 2, "two");
    note(&lab, &first, "far");
    let repo = lab.repo();
    let tree = lab.git(&repo, &["rev-parse", &format!("{first}^{{tree}}")]);
    let mut tip = first.clone();
    for n in 0..49 {
        let message = format!("c{n}");
        tip = lab.git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", &message]);
    }
    lab.git(&repo, &["update-ref", common::MAIN, &tip]);
    let w = lab.connect("w2");
    let r = lab.quiet(&w, &["status"]);
    assert_eq!(r["main_note"]["behind"], 49, "{r}");
    let past = lab.git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", "c49"]);
    lab.git(&repo, &["update-ref", common::MAIN, &past]);
    let r = lab.quiet(&w, &["status"]);
    assert!(r["main_note"].is_null(), "{r}");
}

// 156. 主干提交上的说明是往后追加的：`status` 按来源（第一行冒号前面）各取最后
// 一段，`latest` 里列出，给人看的只说这些；全文仍在 `text`。
#[test]
fn status_shows_what_each_said_last() {
    let lab = Lab::new("notes-last");
    let main = land(&lab, "w1", 2, "two");
    note(&lab, &main, "tests: fail\n- all：失败");
    note(&lab, &main, "lint: ok");
    note(&lab, &main, "tests: pass");
    let w = lab.connect("w2");
    let r = lab.ok(&w, &["status"]);
    let latest = r["main_note"]["latest"].as_array().unwrap();
    assert_eq!(latest.len(), 2, "{r}");
    assert_eq!(latest[0]["source"], "lint");
    assert_eq!(latest[1]["source"], "tests");
    assert_eq!(latest[1]["text"], "tests: pass");
    assert!(
        r["main_note"]["text"]
            .as_str()
            .unwrap()
            .starts_with("tests: fail")
    );
    let said = lab.text(&w, &["status"]);
    assert!(said.contains("有说明：lint: ok；tests: pass"), "{said}");
    assert!(!said.contains("fail"), "{said}");
}

// 存在 refs/notes/aigit 时，内置 git 库下 `status --no-plugins` 读说明也不启动任何 git 进程。
#[test]
fn with_notes_present_status_starts_no_git_with_library() {
    if std::env::var_os("AIGIT_NO_LIB").is_some() {
        return;
    }
    let lab = Lab::new("notes-no-git");
    let first = land(&lab, "w1", 2, "two");
    let _second = land(&lab, "w2", 8, "eight");
    note(&lab, &first, "tests: pass");
    let w = lab.connect("w3");

    let trace = lab.root.join("trace-notes");
    fs::create_dir_all(&trace).unwrap();
    let traced = [
        ("GIT_TRACE2_EVENT", trace.to_str().unwrap()),
        ("AIGIT_NO_RUNNER", "1"),
    ];
    let r = lab.run(&w, &["status", "--no-plugins"], &traced, None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["main_note"]["commit"], first.as_str());
    assert_eq!(r.json["main_note"]["behind"], 1);
    assert_eq!(r.json["main_note"]["text"], "tests: pass");
    let mut started = String::new();
    for file in fs::read_dir(&trace).unwrap() {
        started += &fs::read_to_string(file.unwrap().path()).unwrap();
    }
    assert!(
        started.is_empty(),
        "status with notes present must start 0 git processes under gix: {started}"
    );
}

#[test]
fn status_notes_keep_blank_line_continuations_and_ignore_body_colons() {
    let lab = Lab::new("notes-multiline");
    let main = land(&lab, "w1", 2, "two");
    note(&lab, &main, "plain intro");
    note(
        &lab,
        &main,
        "tests: fail\n- unit failed\n\nsee details: https://example.com/1\n  indented: still tests",
    );
    note(&lab, &main, "lint: ok");
    let w = lab.connect("w2");
    let r = lab.ok(&w, &["status"]);
    let latest = r["main_note"]["latest"].as_array().unwrap();
    assert_eq!(latest.len(), 3, "{r}");
    assert_eq!(latest[0]["source"], "");
    assert_eq!(latest[0]["text"], "plain intro");
    assert_eq!(latest[1]["source"], "tests");
    assert!(
        latest[1]["text"]
            .as_str()
            .unwrap()
            .contains("see details: https://example.com/1"),
        "{latest:?}"
    );
    assert_eq!(latest[2]["source"], "lint");
    assert_eq!(latest[2]["text"], "lint: ok");
}
