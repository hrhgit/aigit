//! Finding the work directory of the landing that broke a test, from
//! `aigit show --json`, after the change is closed.

mod common;

use common::Lab;

fn norm(s: &str) -> String {
    s.replace('\\', "/")
}

/// A one-step `land` (no `publish` first, no `opened` seen by aigit-test):
/// the change is closed by the time the test fails, and the message still
/// goes to its directory. Once the directory is removed, it is kept in
/// `status` as `dir_gone`.
#[test]
fn one_step_land_still_finds_the_directory() {
    let lab = Lab::new("find-dir");
    lab.install_mock_agent();
    lab.git(
        &lab.repo(),
        &[
            "config",
            "aigit-test.cmd",
            "if grep -q bad a/file.txt; then echo 'bad content' >&2; exit 1; fi",
        ],
    );
    assert_eq!(lab.test_run(false)["passed"], true);

    let w1 = lab.connect("w1");
    let culprit = lab.land_file(&w1, "a/file.txt", "bad\n");
    let msg = lab.git(&lab.repo(), &["log", "-1", "--format=%B", &culprit]);
    let change = msg
        .lines()
        .find_map(|l| l.strip_prefix("Aigit-Change: "))
        .expect("landing names its change")
        .trim()
        .to_string();
    let shown = lab.aigit_ok(&lab.repo(), &["show", &change]);
    assert_eq!(shown["change"]["state"], "closed", "{shown}");
    let dir = shown["dir"]["path"].as_str().expect("show gives the dir");
    assert_eq!(shown["dir"]["gone"], false, "{shown}");

    assert_eq!(lab.test_run(false)["passed"], false);
    let st = lab.test_status();
    assert!(st["messages"].as_array().unwrap().is_empty(), "{st}");
    let log = norm(&lab.agent_log());
    assert!(
        log.contains(&format!("tell --dir {} --key aigit-test", norm(dir))),
        "expected tell to {dir} in agent log:\n{log}"
    );

    // Fixed, then broken again from the same directory, which is then removed.
    lab.land_file(&w1, "a/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    let again = lab.land_file(&w1, "a/file.txt", "bad again\n");
    lab.git(
        &lab.repo(),
        &["worktree", "remove", "--force", w1.to_str().unwrap()],
    );
    assert_eq!(lab.test_run(false)["passed"], false);
    let st = lab.test_status();
    assert_eq!(st["messages"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["messages"][0]["reason"], "dir_gone", "{st}");
    assert_eq!(st["messages"][0]["commit"], again, "{st}");
}
