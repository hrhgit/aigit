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
    assert!(st["held"].as_array().unwrap().is_empty(), "{st}");
    let log = norm(&lab.agent_log());
    assert!(
        log.contains(&format!(
            "cwd={} args=tell --key aigit-test --todo --paths-from -",
            norm(dir)
        )),
        "expected tell via -C to {dir} in agent log:\n{log}"
    );
    assert!(log.contains("stdin=a/file.txt,"), "{log}");
}

/// A landing from another machine (`dir.gone == null`) must NOT be treated as a
/// local directory even if the same path exists locally: no `agent tell` call is
/// made and `status` keeps it in `held` with reason `dir_remote`.
#[test]
fn remote_machine_dir_is_held_as_dir_remote() {
    let lab = Lab::new("find-dir-remote");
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

    // Prepare a commit that writes bad content, then publish & land via `aigit request`
    // carrying a `dir` from another machine whose `path` happens to exist locally.
    let w1 = lab.connect("w1");
    let main = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    lab.write(&w1, "a/file.txt", "bad\n");
    lab.git(&w1, &["add", "-A"]);
    let tree = lab.git(&w1, &["write-tree"]);
    let change = "0123456789abcdef0123456789abcdef";
    let msg = format!("from afar\n\nAigit-Change: {change}\n");
    let commit = lab.git(&w1, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let far = serde_json::json!({
        "machine": "other-machine",
        "path": w1.to_str().unwrap(),
        "git_dir": "worktrees/w1",
        "id": "remote-id"
    });
    let pub_req = serde_json::json!({
        "op": "publish", "change": change, "commit": commit, "dir": far
    })
    .to_string();
    let r = lab.aigit_raw(&lab.repo(), &["request"], &[], Some(&pub_req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let land_req =
        serde_json::json!({"op": "enqueue", "change": change, "version": commit}).to_string();
    let r = lab.aigit_raw(&lab.repo(), &["request"], &[], Some(&land_req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    // Run the queue to land the enqueued remote change.
    let r = lab.aigit_raw(&lab.repo(), &["queue", "run"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);

    let shown = lab.aigit_ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["dir"]["gone"], serde_json::Value::Null, "{shown}");

    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(
        lab.agent_log().trim().is_empty(),
        "remote dir must not invoke local agent tell:\n{}",
        lab.agent_log()
    );
    let st = lab.test_status();
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["reason"], "dir_remote", "{st}");
    assert_eq!(st["held"][0]["dir"], serde_json::Value::Null, "{st}");
}
