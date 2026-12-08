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

const FAR_CHANGE: &str = "0123456789abcdef0123456789abcdef";

/// Land, through `aigit request`, a change that breaks `a/file.txt` and was
/// published from another machine whose `path` happens to exist here.
/// Returns that path.
fn land_from_afar(lab: &Lab) -> String {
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
    let main = lab.git(&lab.repo(), &["rev-parse", "refs/aigit/main"]);
    lab.write(&w1, "a/file.txt", "bad\n");
    lab.git(&w1, &["add", "-A"]);
    let tree = lab.git(&w1, &["write-tree"]);
    let change = FAR_CHANGE;
    let msg = format!("from afar\n\nAigit-Change: {change}\n");
    let commit = lab.git(&w1, &["commit-tree", &tree, "-p", &main, "-m", &msg]);
    let far = serde_json::json!({
        "machine": "other-machine",
        "path": w1.to_str().unwrap(),
        "git_dir": "worktrees/w1",
        "id": "remote-id"
    });
    let no_runner = [("AIGIT_NO_RUNNER", "1")];
    let pub_req = serde_json::json!({
        "op": "publish", "change": change, "commit": commit, "dir": far
    })
    .to_string();
    let r = lab.aigit_raw(&lab.repo(), &["request"], &no_runner, Some(&pub_req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let land_req =
        serde_json::json!({"op": "enqueue", "change": change, "version": commit}).to_string();
    let r = lab.aigit_raw(&lab.repo(), &["request"], &no_runner, Some(&land_req));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    let entry_id = r.json["entry"]
        .as_i64()
        .unwrap_or_else(|| panic!("missing entry id: {} {}", r.out, r.err));
    // Run the queue without racing a detached runner and wait until landed.
    lab.run_queue_until_landed(entry_id);

    let shown = lab.aigit_ok(&lab.repo(), &["show", change]);
    assert_eq!(shown["dir"]["gone"], serde_json::Value::Null, "{shown}");
    w1.to_str().unwrap().to_string()
}

/// A landing from another machine (`dir.gone == null`) must NOT be treated as a
/// local directory even if the same path exists locally: no `agent tell` call is
/// made, and without `aigit-upstream` `status` keeps it in `held` with reason
/// `dir_remote`.
#[test]
fn remote_machine_dir_is_held_as_dir_remote() {
    let lab = Lab::new("find-dir-remote");
    lab.install_mock_agent();
    let path = land_from_afar(&lab);

    assert_eq!(lab.test_run(false)["passed"], false);
    assert!(
        lab.agent_log().trim().is_empty(),
        "remote dir must not invoke local agent tell:\n{}",
        lab.agent_log()
    );
    let st = lab.test_status();
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["reason"], "dir_remote", "{st}");
    assert_eq!(st["held"][0]["dir"], path.as_str(), "{st}");
}

/// With `aigit-upstream` installed, the words for a directory on another
/// machine go through its mailbox (`aigit upstream at <change> -- agent tell
/// …`), the files as `--path`; so do `--checking`, the confirmation and
/// `--clear` after (`docs/plus/upstream/README.md`, the mailbox).
#[test]
fn remote_machine_dir_is_told_through_the_mailbox() {
    let lab = Lab::new("find-dir-mailbox");
    lab.install_mock_agent();
    let log = lab.root.join("upstream.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s' \"$*\" | tr '\\n' '~' >> '{0}'\necho >> '{0}'\necho '{{\"ok\":true,\"ran\":false,\"mail\":1,\"machine\":\"other-machine\"}}'\n",
        log.display()
    );
    // One line per call, the newlines of the words written as `~`.
    let bin = lab.root.join("bin").join("aigit-upstream");
    std::fs::write(&bin, script).unwrap();
    std::process::Command::new("chmod")
        .args(["+x"])
        .arg(&bin)
        .status()
        .unwrap();
    land_from_afar(&lab);

    let broken = lab.main();
    assert_eq!(lab.test_run(false)["passed"], false);
    let st = lab.test_status();
    assert!(st["held"].as_array().unwrap().is_empty(), "{st}");
    assert!(lab.agent_log().trim().is_empty(), "{}", lab.agent_log());
    let said = std::fs::read_to_string(&log).unwrap();
    let head = format!("at {FAR_CHANGE} --json -- agent tell --key aigit-test");
    let first = said.lines().next().unwrap_or("");
    assert!(
        first.starts_with(&format!(
            "{head} --path a/file.txt --todo --text aigit-test："
        )),
        "{said}"
    );
    assert!(first.ends_with(&format!("--main {broken}")), "{said}");

    // Fixed here: main moves on, the remote directory is told it is being
    // checked, then the words are taken back, both through the mailbox.
    let w2 = lab.connect("w2");
    lab.land_file(&w2, "a/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    let said = std::fs::read_to_string(&log).unwrap();
    let rest: Vec<&str> = said.lines().skip(1).collect();
    assert_eq!(
        rest,
        [format!("{head} --checking"), format!("{head} --clear")],
        "{said}"
    );
    assert!(lab.agent_log().trim().is_empty(), "{}", lab.agent_log());
}

/// Install a stateful mock `aigit-upstream` that assigns incrementing mail IDs
/// on `at`, logs every `at` invocation, and serves `status --json` from `status_file`.
fn install_stateful_upstream(
    lab: &Lab,
    log: &std::path::Path,
    seq_file: &std::path::Path,
    status_file: &std::path::Path,
) {
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = status ]; then\n\
           cat '{status}'\n\
           exit 0\n\
         fi\n\
         n=$(cat '{seq}' 2>/dev/null || echo 0)\n\
         n=$((n + 1))\n\
         echo \"$n\" > '{seq}'\n\
         printf '%d|%s' \"$n\" \"$*\" | tr '\\n' '~' >> '{log}'\n\
         echo >> '{log}'\n\
         printf '{{\"ok\":true,\"ran\":false,\"mail\":%d,\"machine\":\"other-machine\"}}\\n' \"$n\"\n",
        status = status_file.display(),
        seq = seq_file.display(),
        log = log.display(),
    );
    let bin = lab.root.join("bin").join("aigit-upstream");
    std::fs::write(&bin, script).unwrap();
    std::process::Command::new("chmod")
        .args(["+x"])
        .arg(&bin)
        .status()
        .unwrap();
}

/// Followups #95: if a remote `--todo` mailbox letter was `aborted` (or stayed
/// `new`/`failed`) on the other machine, the next failing round MUST resend the
/// full `--todo --text ... --main <sha>` rather than only sending `--main`.
/// Once `aigit upstream status --json` shows the letter finished (`done`), the
/// following failing round switches back to lightweight `--main` confirmation.
#[test]
fn remote_aborted_mail_resends_full_todo_until_confirmed_done() {
    let lab = Lab::new("find-dir-aborted-resend");
    let log = lab.root.join("upstream.log");
    let seq = lab.root.join("upstream.seq");
    let status = lab.root.join("upstream-status.json");
    std::fs::write(&status, r#"{"ok":true,"mail":[]}"#).unwrap();
    install_stateful_upstream(&lab, &log, &seq, &status);

    land_from_afar(&lab);
    let m1 = lab.main();
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines1: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines1.len(), 1, "{lines1:?}");
    assert!(lines1[0].starts_with("1|at "), "{lines1:?}");
    assert!(
        lines1[0].contains("--todo --text aigit-test："),
        "{lines1:?}"
    );
    assert!(lines1[0].ends_with(&format!("--main {m1}")), "{lines1:?}");

    // Mail #1 was picked up by the remote machine and `aborted` before finishing!
    std::fs::write(
        &status,
        r#"{"ok":true,"mail":[{"id":1,"state":"aborted","result":"interrupted"}]}"#,
    )
    .unwrap();
    let w2 = lab.connect("w2");
    let m2 = lab.land_file(&w2, "b/file.txt", "unrelated-1\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines2: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    // Call 2 is `--checking`; Call 3 MUST be a full `--todo --text` resend, NOT bare `--main`!
    assert_eq!(lines2.len(), 3, "{lines2:?}");
    assert!(lines2[1].contains("--checking"), "{lines2:?}");
    assert!(
        lines2[2].starts_with("3|at ")
            && lines2[2].contains("--todo --text aigit-test：")
            && lines2[2].ends_with(&format!("--main {m2}")),
        "aborted mail must trigger full --todo resend: {lines2:?}"
    );

    // Mail #3 is still `new` (not finished yet) -> next failing round also resends full `--todo`.
    std::fs::write(&status, r#"{"ok":true,"mail":[{"id":3,"state":"new"}]}"#).unwrap();
    let m3 = lab.land_file(&w2, "b/file.txt", "unrelated-2\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines3: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines3.len(), 5, "{lines3:?}");
    assert!(
        lines3[4].starts_with("5|at ")
            && lines3[4].contains("--todo --text aigit-test：")
            && lines3[4].ends_with(&format!("--main {m3}")),
        "unfinished `new` mail must trigger full --todo resend: {lines3:?}"
    );

    // Now mail #5 finished `done` (absent from `undone` list) -> next round sends bare `--main`!
    std::fs::write(&status, r#"{"ok":true,"mail":[]}"#).unwrap();
    let m4 = lab.land_file(&w2, "b/file.txt", "unrelated-3\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines4: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines4.len(), 7, "{lines4:?}");
    assert!(
        lines4[6].starts_with("7|at ")
            && !lines4[6].contains("--todo")
            && !lines4[6].contains("--text")
            && lines4[6].ends_with(&format!("--main {m4}")),
        "confirmed done mail should use lightweight --main confirmation: {lines4:?}"
    );

    // If mail #7 (`--main`) itself reports `dir_gone`, move block to `held` (`dir_gone`)
    // and stop sending further mailbox letters on subsequent failing rounds!
    std::fs::write(
        &status,
        r#"{"ok":true,"mail":[{"id":7,"state":"dir_gone","result":"missing"}]}"#,
    )
    .unwrap();
    lab.land_file(&w2, "b/file.txt", "unrelated-4\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let st = lab.test_status();
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["reason"], "dir_gone", "{st}");
    let count_after_gone = std::fs::read_to_string(&log).unwrap().lines().count();
    lab.land_file(&w2, "b/file.txt", "unrelated-5\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().count(),
        count_after_gone,
        "must not keep sending mails once remote dir_gone moved block to held"
    );
}
