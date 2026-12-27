//! What plugins wrote on main's commits, shown by `status`
//! (docs/core/acceptance/README.md #156).

use crate::common;
use crate::common::Lab;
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
fn with_notes_present_status_uses_the_library_for_notes() {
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
        !started
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .any(|event| {
                event["event"] == "cmd_name"
                    && matches!(
                        event["name"].as_str(),
                        Some("notes" | "log" | "rev-list" | "cat-file")
                    )
            }),
        "status must read notes with the Git library: {started}"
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

#[test]
fn older_tests_note_states_untested_count_and_newer_pass_hides_older_fail() {
    let lab = Lab::new("notes-tests-latest-untested");
    let first = land(&lab, "w1", 2, "two");
    let repo = lab.repo();
    let tree = lab.git(&repo, &["rev-parse", &format!("{first}^{{tree}}")]);
    let mut commits = vec![first.clone()];
    let mut tip = first.clone();
    for n in 1..=20 {
        let msg = format!("step-{n}");
        tip = lab.git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", &msg]);
        commits.push(tip.clone());
    }
    lab.git(&repo, &["update-ref", common::MAIN, &tip]);
    let w = lab.connect("w2");

    // Only an older commit (20 commits behind main) has a `tests: fail` note:
    // status states it is the latest tested commit and 20 commits after it are untested.
    let c_old = &commits[0];
    note(&lab, c_old, "tests: fail\n- all：失败");
    let st_old = lab.quiet(&w, &["status", "--no-plugins"]);
    assert_eq!(st_old["main_note"]["commit"], c_old.as_str(), "{st_old}");
    assert_eq!(st_old["main_note"]["behind"], 20, "{st_old}");
    assert_eq!(
        st_old["main_note"]["latest"].as_array().unwrap().len(),
        1,
        "{st_old}"
    );
    let text_old = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        text_old.contains(&format!(
            "最新测过的是较早的主干提交 {}（非当前主干，之后还有 20 个提交没测）：tests: fail",
            &c_old[..8]
        )),
        "older tests note must name latest tested commit and untested count:\n{text_old}"
    );

    // A newer commit (5 commits behind main) passes tests, and current main has a `lint:` note:
    // JSON keeps both latest sources (with structured `outcome`), while status text only shows
    // current main's note (older `tests: pass` is no longer shown, and older `fail` stays hidden).
    let c_pass = &commits[15];
    let c_main = &commits[20];
    note(&lab, c_pass, "tests: pass");
    note(&lab, c_main, "lint: ok");
    let st_pass = lab.quiet(&w, &["status", "--no-plugins"]);
    let latest = st_pass["main_note"]["latest"].as_array().unwrap();
    assert_eq!(latest.len(), 2, "{st_pass}");
    let tests_item = latest.iter().find(|x| x["source"] == "tests").unwrap();
    assert_eq!(tests_item["commit"], c_pass.as_str(), "{st_pass}");
    assert_eq!(tests_item["behind"], 5, "{st_pass}");
    assert_eq!(tests_item["outcome"], "pass", "{st_pass}");
    assert_eq!(tests_item["text"], "tests: pass", "{st_pass}");
    let lint_item = latest.iter().find(|x| x["source"] == "lint").unwrap();
    assert_eq!(lint_item["outcome"], "ok", "{st_pass}");
    let text_pass = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        text_pass.contains(&format!("主干 {} 上有说明：lint: ok", &c_main[..8])),
        "current main lint note missing:\n{text_pass}"
    );
    assert!(
        !text_pass.contains(&c_pass[..8])
            && !text_pass.contains("tests: pass")
            && !text_pass.contains("没测"),
        "older passing tests note must not appear in status text:\n{text_pass}"
    );
    assert!(
        !text_pass.contains(&c_old[..8]) && !text_pass.contains("fail"),
        "newer pass must hide earlier fail:\n{text_pass}"
    );

    // Once current main itself passes tests, both current-main notes are shown on one line.
    note(&lab, c_main, "tests: pass");
    let text_cur = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        text_cur.contains(&format!(
            "主干 {} 上有说明：lint: ok；tests: pass",
            &c_main[..8]
        )),
        "current main should group notes on one line:\n{text_cur}"
    );
    assert!(
        !text_cur.contains("没测") && !text_cur.contains("fail") && !text_cur.contains(&c_old[..8]),
        "current main pass must not mention untested lag or older fail:\n{text_cur}"
    );
}

#[test]
fn older_flaky_and_pass_notes_are_hidden_in_text_while_older_fail_and_current_are_shown() {
    let lab = Lab::new("notes-filter-older-non-fail");
    let first = land(&lab, "w1", 2, "two");
    let repo = lab.repo();
    let tree = lab.git(&repo, &["rev-parse", &format!("{first}^{{tree}}")]);
    let mut commits = vec![first.clone()];
    let mut tip = first.clone();
    for n in 1..=8 {
        let msg = format!("step-{n}");
        tip = lab.git(&repo, &["commit-tree", &tree, "-p", &tip, "-m", &msg]);
        commits.push(tip.clone());
    }

    // 1. Flaky note on CURRENT main (`behind == 0`) is shown in both JSON and text.
    let c_flaky = &commits[2];
    lab.git(&repo, &["update-ref", common::MAIN, c_flaky]);
    let w = lab.connect("w2");
    note(
        &lab,
        c_flaky,
        "tests: flaky（时好时坏，不怪任何落地）\n- all：时好时坏（不怪任何落地）",
    );
    let st_cur = lab.quiet(&w, &["status", "--no-plugins"]);
    assert_eq!(st_cur["main_note"]["behind"], 0, "{st_cur}");
    assert_eq!(
        st_cur["main_note"]["latest"][0]["outcome"], "flaky",
        "{st_cur}"
    );
    let txt_cur = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        txt_cur.contains(&format!(
            "主干 {} 上有说明：tests: flaky（时好时坏，不怪任何落地）",
            &c_flaky[..8]
        )),
        "current main flaky note must still be shown:\n{txt_cur}"
    );

    // 2. Main advances 6 commits (`behind == 6`), with an even earlier `tests: fail` behind `c_flaky`:
    //    JSON preserves `latest` (source=tests, outcome=flaky, behind=6),
    //    while `aigit status` text hides older flaky (and earlier superseded fail).
    note(&lab, &commits[0], "tests: fail\n- all：失败");
    note(&lab, &commits[3], "lint: ok");
    let c_head = &commits[8];
    lab.git(&repo, &["update-ref", common::MAIN, c_head]);
    lab.quiet(&w, &["sync"]);
    let st_old_flaky = lab.quiet(&w, &["status", "--no-plugins"]);
    let latest = st_old_flaky["main_note"]["latest"].as_array().unwrap();
    let tests_entry = latest.iter().find(|x| x["source"] == "tests").unwrap();
    assert_eq!(tests_entry["commit"], c_flaky.as_str(), "{st_old_flaky}");
    assert_eq!(tests_entry["behind"], 6, "{st_old_flaky}");
    assert_eq!(tests_entry["outcome"], "flaky", "{st_old_flaky}");
    let lint_entry = latest.iter().find(|x| x["source"] == "lint").unwrap();
    assert_eq!(lint_entry["behind"], 5, "{st_old_flaky}");
    assert_eq!(lint_entry["outcome"], "ok", "{st_old_flaky}");
    let txt_old_flaky = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        !txt_old_flaky.contains("flaky")
            && !txt_old_flaky.contains("时好时坏")
            && !txt_old_flaky.contains("lint: ok")
            && !txt_old_flaky.contains("tests: fail")
            && !txt_old_flaky.contains("有说明")
            && !txt_old_flaky.contains("最新测过")
            && !txt_old_flaky.contains("较早的主干提交")
            && !txt_old_flaky.contains(&c_flaky[..8]),
        "older flaky/ok notes must not appear in status text:\n{txt_old_flaky}"
    );

    // 3. Older `tests: pass` (`behind == 4`) is also kept in JSON and hidden in text.
    let c_pass = &commits[4];
    note(&lab, c_pass, "tests: pass (core)");
    let st_old_pass = lab.quiet(&w, &["status", "--no-plugins"]);
    let tests_pass = st_old_pass["main_note"]["latest"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["source"] == "tests")
        .unwrap();
    assert_eq!(tests_pass["outcome"], "pass", "{st_old_pass}");
    assert_eq!(tests_pass["behind"], 4, "{st_old_pass}");
    let txt_old_pass = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        !txt_old_pass.contains("tests: pass")
            && !txt_old_pass.contains("较早的主干提交")
            && !txt_old_pass.contains(&c_pass[..8]),
        "older pass note must not appear in status text:\n{txt_old_pass}"
    );

    // 4. Older `tests: fail` (`behind == 2`) and older `lint: fail` (`behind == 1`) ARE shown.
    let c_fail = &commits[6];
    let c_lint_fail = &commits[7];
    note(&lab, c_fail, "tests: fail\n- unit：失败");
    note(&lab, c_lint_fail, "lint: fail\n- unused");
    let st_fail = lab.quiet(&w, &["status", "--no-plugins"]);
    let latest_fail = st_fail["main_note"]["latest"].as_array().unwrap();
    assert_eq!(
        latest_fail.iter().find(|x| x["source"] == "tests").unwrap()["outcome"],
        "fail"
    );
    assert_eq!(
        latest_fail.iter().find(|x| x["source"] == "lint").unwrap()["outcome"],
        "fail"
    );
    let txt_fail = lab.text(&w, &["status", "--no-plugins"]);
    assert!(
        txt_fail.contains(&format!(
            "最新测过的是较早的主干提交 {}（非当前主干，之后还有 2 个提交没测）：tests: fail",
            &c_fail[..8]
        )),
        "older tests: fail must still be shown:\n{txt_fail}"
    );
    assert!(
        txt_fail.contains(&format!(
            "较早的主干提交 {}（非当前主干，之后还有 1 个提交无新说明）上有说明：lint: fail",
            &c_lint_fail[..8]
        )),
        "older lint: fail must still be shown:\n{txt_fail}"
    );
}
