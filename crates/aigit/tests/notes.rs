//! What plugins wrote on main's commits, shown by `status`.
mod common;

use common::Lab;
use std::fs;

fn land(lab: &Lab, name: &str, n: usize, text: &str) -> String {
    let w = lab.connect(name);
    lab.set_line(&w, "f.txt", n, text);
    let r = lab.ok(&w, &["land"]);
    assert_eq!(r["entry"]["state"], "landed", "{r}");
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
    let traced = [("GIT_TRACE2_EVENT", trace.to_str().unwrap())];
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
