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
/// machine go through its mailbox (`aigit upstream at <change> --stdin -- agent tell
/// --paths-from - …`); so do `--checking`, the confirmation and
/// `--clear` after (`docs/plus/upstream/README.md`, the mailbox).
#[test]
fn remote_machine_dir_is_told_through_the_mailbox() {
    let lab = Lab::new("find-dir-mailbox");
    lab.install_mock_agent();
    let log = lab.root.join("upstream.log");
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = mail ] && [ \"$2\" = show ]; then\n\
           printf '{{\"ok\":true,\"id\":1,\"mail_box\":\"box-1\",\"change\":\"{chg}\",\"state\":\"done\",\"result\":\"ok\"}}\\n'\n\
           exit 0\n\
         fi\n\
         cat >> '{log}'\n\
         echo >> '{log}'\n\
         echo '{{\"ok\":true,\"ran\":false,\"mail\":1,\"mail_box\":\"box-1\",\"machine\":\"other-machine\"}}'\n",
        chg = FAR_CHANGE,
        log = log.display()
    );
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
    let entries: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["change"], FAR_CHANGE);
    assert_eq!(entries[0]["stdin"], "a/file.txt\n");
    let args: Vec<&str> = entries[0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert_eq!(
        &args[..7],
        [
            "agent",
            "tell",
            "--key",
            "aigit-test",
            "--todo",
            "--paths-from",
            "-"
        ]
    );
    assert!(
        args.windows(2).any(|w| w == ["--main", broken.as_str()]),
        "{args:?}"
    );
    assert_eq!(args.last(), Some(&"--json"), "{args:?}");

    // Fixed here: main moves on, the remote directory is told it is being
    // checked, then the words are taken back, both through the mailbox.
    let w2 = lab.connect("w2");
    lab.land_file(&w2, "a/file.txt", "ok\n");
    assert_eq!(lab.test_run(false)["passed"], true);
    let entries: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert_eq!(
        entries[1]["args"],
        serde_json::json!([
            "agent",
            "tell",
            "--key",
            "aigit-test",
            "--checking",
            "--json"
        ])
    );
    assert_eq!(
        entries[2]["args"],
        serde_json::json!(["agent", "tell", "--key", "aigit-test", "--clear", "--json"])
    );
    assert!(lab.agent_log().trim().is_empty(), "{}", lab.agent_log());
}

/// Install a stateful mock `aigit-upstream` that assigns incrementing mail IDs
/// on `at` (tagged with the current `box_file` UUID), logs every `at` invocation,
/// and serves `mail show <id> --json` from per-id files (`<mail_dir>/<id>.json`).
fn install_stateful_upstream(
    lab: &Lab,
    log: &std::path::Path,
    seq_file: &std::path::Path,
    box_file: &std::path::Path,
    mail_dir: &std::path::Path,
) {
    std::fs::create_dir_all(mail_dir).unwrap();
    if !box_file.exists() {
        std::fs::write(box_file, "box-1").unwrap();
    }
    let script = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = mail ] && [ \"$2\" = show ]; then\n\
           id=\"$3\"\n\
           f='{mdir}/'\"$id\"'.json'\n\
           if [ -f \"$f\" ]; then\n\
             cat \"$f\"\n\
             exit 0\n\
           fi\n\
           printf '{{\"ok\":false,\"error\":\"not_found\",\"message\":\"missing %s\"}}\\n' \"$id\"\n\
           exit 1\n\
         fi\n\
         n=$(cat '{seq}' 2>/dev/null || echo 0)\n\
         n=$((n + 1))\n\
         echo \"$n\" > '{seq}'\n\
         box=$(cat '{boxf}' 2>/dev/null || echo box-1)\n\
         body=$(cat)\n\
         printf '%d|%s\\n' \"$n\" \"$body\" >> '{log}'\n\
         printf '{{\"ok\":true,\"ran\":false,\"mail\":%d,\"mail_box\":\"%s\",\"machine\":\"other-machine\"}}\\n' \"$n\" \"$box\"\n",
        mdir = mail_dir.display(),
        seq = seq_file.display(),
        boxf = box_file.display(),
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

/// Followups #95 / #105 + M10: query `aigit upstream mail show <id> --json` so
/// dismissed `failed`/`aborted` letters are NOT mistaken for `done`, do NOT trigger
/// phantom `--checking` mails (M10), and still trigger a full `--todo` resend; once
/// `mail show` explicitly reports `done`, send `--checking` and switch back to
/// lightweight `--main` confirmation; `dir_gone` (even if dismissed) moves the block
/// to `held` (`dir_gone`) without sending phantom `--checking`.
#[test]
fn remote_aborted_mail_resends_full_todo_until_confirmed_done() {
    let lab = Lab::new("find-dir-aborted-resend");
    let log = lab.root.join("upstream.log");
    let seq = lab.root.join("upstream.seq");
    let box_file = lab.root.join("upstream.box");
    let mail_dir = lab.root.join("upstream-mail");
    install_stateful_upstream(&lab, &log, &seq, &box_file, &mail_dir);
    let set_mail = |id: i64, json: &str| {
        std::fs::write(mail_dir.join(format!("{id}.json")), json).unwrap();
    };

    land_from_afar(&lab);
    let m1 = lab.main();
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines1: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines1.len(), 1, "{lines1:?}");
    assert!(lines1[0].starts_with("1|{"), "{lines1:?}");
    assert!(
        lines1[0].contains("\"--todo\"") && lines1[0].contains("aigit-test："),
        "{lines1:?}"
    );
    assert!(
        lines1[0].contains(&format!("\"--main\",\"{m1}\"")),
        "{lines1:?}"
    );

    // Mail #1 was `aborted` AND dismissed -> MUST NOT send phantom `--checking` (M10)
    // and MUST resend full `--todo` as mail #2!
    set_mail(
        1,
        r#"{"ok":true,"id":1,"mail_box":"box-1","state":"aborted","dismissed":1700000100,"result":"interrupted"}"#,
    );
    let w2 = lab.connect("w2");
    let m2 = lab.land_file(&w2, "b/file.txt", "unrelated-1\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines2: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines2.len(),
        2,
        "M10: aborted mail must not emit phantom --checking: {lines2:?}"
    );
    assert!(
        lines2[1].starts_with("2|{")
            && lines2[1].contains("\"--todo\"")
            && lines2[1].contains(&format!("\"--main\",\"{m2}\"")),
        "dismissed aborted mail must trigger full --todo resend: {lines2:?}"
    );

    // Mail #2 is still `new` -> NO phantom `--checking` (M10), resends full `--todo` as mail #3.
    set_mail(
        2,
        r#"{"ok":true,"id":2,"mail_box":"box-1","state":"new","dismissed":null,"result":""}"#,
    );
    let m3 = lab.land_file(&w2, "b/file.txt", "unrelated-2\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines3: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines3.len(),
        3,
        "M10: new mail must not emit phantom --checking: {lines3:?}"
    );
    assert!(
        lines3[2].starts_with("3|{")
            && lines3[2].contains("\"--todo\"")
            && lines3[2].contains(&format!("\"--main\",\"{m3}\"")),
        "unfinished `new` mail must trigger full --todo resend: {lines3:?}"
    );

    // Now mail #3 explicitly reports `state: "done"` -> next round sends `--checking` (#4)
    // and lightweight bare `--main` (#5)!
    set_mail(
        3,
        r#"{"ok":true,"id":3,"mail_box":"box-1","state":"done","dismissed":null,"result":"ok"}"#,
    );
    let m4 = lab.land_file(&w2, "b/file.txt", "unrelated-3\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines4: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines4.len(), 5, "{lines4:?}");
    assert!(lines4[3].contains("\"--checking\""), "{lines4:?}");
    assert!(
        lines4[4].starts_with("5|{")
            && !lines4[4].contains("\"--todo\"")
            && !lines4[4].contains("\"--text\"")
            && lines4[4].contains("\"confirm_only\":true")
            && lines4[4].contains(&format!("\"--main\",\"{m4}\"")),
        "confirmed done mail should use lightweight --main confirmation: {lines4:?}"
    );

    // If mail #5 reports `dir_gone` (even if dismissed!), do NOT send phantom `--checking`,
    // move block to `held` (`dir_gone`), and stop sending further mailbox letters!
    set_mail(
        5,
        r#"{"ok":true,"id":5,"mail_box":"box-1","state":"dir_gone","dismissed":1700000200,"result":"missing"}"#,
    );
    lab.land_file(&w2, "b/file.txt", "unrelated-4\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let st = lab.test_status();
    assert_eq!(st["held"].as_array().unwrap().len(), 1, "{st}");
    assert_eq!(st["held"][0]["reason"], "dir_gone", "{st}");
    let count_after_gone = std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(
        count_after_gone, 5,
        "M10: dir_gone must not send phantom --checking"
    );
    lab.land_file(&w2, "b/file.txt", "unrelated-5\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().lines().count(),
        count_after_gone,
        "must not keep sending mails once remote dir_gone moved block to held"
    );
}

/// 回归 S18：远端 `agent tell --main` 退出码 0 记成 `state: "done"`，但 `result` JSON 里
/// `confirmed: false`（远端 todo 已被清掉）时，下一轮不得再发空 `--main` 确认，必须补发完整 `--todo`。
#[test]
fn remote_confirm_done_with_confirmed_false_triggers_full_todo_resend() {
    let lab = Lab::new("find-dir-s18");
    let log = lab.root.join("upstream.log");
    let seq = lab.root.join("upstream.seq");
    let box_file = lab.root.join("upstream.box");
    let mail_dir = lab.root.join("upstream-mail");
    install_stateful_upstream(&lab, &log, &seq, &box_file, &mail_dir);
    let set_mail = |id: i64, json: &str| {
        std::fs::write(mail_dir.join(format!("{id}.json")), json).unwrap();
    };

    land_from_afar(&lab);
    assert_eq!(lab.test_run(false)["passed"], false);
    // Mail #1 (--todo) finished done.
    set_mail(
        1,
        r#"{"ok":true,"id":1,"mail_box":"box-1","args":["agent","tell","--key","aigit-test","--todo","--text","fix"],"state":"done","result":"{\"ok\":true,\"confirmed\":false}\n"}"#,
    );
    let w2 = lab.connect("w2");
    let m2 = lab.land_file(&w2, "b/file.txt", "step-2\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    // #2 = --checking, #3 = bare --main confirmation.
    let lines2: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines2.len(), 3, "{lines2:?}");
    assert!(
        lines2[2].contains("\"confirm_only\":true")
            && lines2[2].contains(&format!("\"--main\",\"{m2}\"")),
        "{lines2:?}"
    );

    // Mail #3 (confirm-only `--main`, marked by `meta.confirm_only`) finished `done`,
    // but remote agent returned `confirmed: false`!
    set_mail(
        3,
        r#"{"ok":true,"id":3,"mail_box":"box-1","meta":{"confirm_only":true},"state":"done","result":"{\"ok\":true,\"confirmed\":false}\n"}"#,
    );
    let m3 = lab.land_file(&w2, "b/file.txt", "step-3\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let lines3: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines3.len(),
        4,
        "S18: confirmed:false 不应发 --checking，应直接重发完整 --todo：{lines3:?}"
    );
    assert!(
        lines3[3].contains("\"--todo\"")
            && lines3[3].contains("aigit-test：")
            && lines3[3].contains(&format!("\"--main\",\"{m3}\"")),
        "S18: confirmed:false 必须补发完整 --todo：{lines3:?}"
    );
}

/// 回归 S19：服务器重建 `mail.db` 后新信箱 `mail_box` 变了，新信复用旧号 #1 且状态是 `dir_gone`；
/// `aigit-test` 按 `(told_mail_id, told_mail_box)` 核对出不匹配，不得误把活目录打入 `held(dir_gone)`。
#[test]
fn remote_rebuilt_mailbox_id_collision_never_marks_live_dir_gone() {
    let lab = Lab::new("find-dir-s19");
    let log = lab.root.join("upstream.log");
    let seq = lab.root.join("upstream.seq");
    let box_file = lab.root.join("upstream.box");
    let mail_dir = lab.root.join("upstream-mail");
    install_stateful_upstream(&lab, &log, &seq, &box_file, &mail_dir);

    land_from_afar(&lab);
    assert_eq!(lab.test_run(false)["passed"], false);

    // 模拟服务器重建 mail.db：mail_box 换成了 box-rebuilt，且新信 #1（属于别的改动）是 dir_gone！
    std::fs::write(&box_file, "box-rebuilt").unwrap();
    std::fs::write(&seq, "1").unwrap();
    std::fs::write(
        mail_dir.join("1.json"),
        r#"{"ok":true,"id":1,"mail_box":"box-rebuilt","change":"ffffffffffffffffffffffffffffffff","dir":"/other/gone","state":"dir_gone","result":"gone"}"#,
    )
    .unwrap();

    let w2 = lab.connect("w2");
    let m2 = lab.land_file(&w2, "b/file.txt", "step-2\n");
    assert_eq!(lab.test_run(false)["passed"], false);
    let st = lab.test_status();
    assert!(
        st["held"].as_array().unwrap().is_empty(),
        "S19: 新信箱同号 dir_gone 绝不能把原活目录打入 held：{st}"
    );
    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[1].contains("\"--todo\"")
            && lines[1].contains("aigit-test：")
            && lines[1].contains(&format!("\"--main\",\"{m2}\"")),
        "S19: 识别出旧信箱失效后应向新信箱补发完整 --todo：{lines:?}"
    );
}
