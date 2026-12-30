use aigit_test_kit::TestRepo;
use serde_json::Value;
use std::path::Path;

fn setup(name: &str) -> TestRepo {
    let bin = aigit_test_kit::cargo_bin!("aigit-line");
    let mut lab = TestRepo::new("aigit-line", name, bin);
    lab.link_bin(bin, "aigit-line");
    lab.set_env("AIGIT_NO_RUNNER", "1");
    lab.write(&lab.repo, "scope/change", "initial\n");
    lab.write(&lab.repo, "peer", "old peer\n");
    lab.git(&lab.repo, &["add", "."]);
    lab.git(&lab.repo, &["commit", "-qm", "initial"]);
    lab.init_aigit();
    lab
}

fn trial(lab: &TestRepo, work: &Path, args: &[&str]) -> Value {
    let args = [&["line", "try"][..], args].concat();
    lab.aigit(work, &args)
}

#[test]
fn selected_version_syncs_before_validation_and_switch_preserves_peer_landing() {
    let lab = setup("select");
    let work = lab.connect("work");
    let peer = lab.connect("peer-work");
    let base = lab.main_commit();
    trial(&lab, &work, &["start", "compare two approaches"]);
    lab.write(&work, "scope/change", "version one\n");
    trial(&lab, &work, &["save", "first result"]);
    lab.write(&work, "scope/change", "version two\n");
    trial(&lab, &work, &["save", "second result"]);

    lab.write(&peer, "peer", "new peer\n");
    lab.aigit(&peer, &["land", "-m", "peer work"]);
    lab.aigit(&lab.repo, &["queue", "run"]);
    assert_ne!(lab.main_commit(), base);
    assert_eq!(lab.read(&work, "peer"), "old peer\n");
    assert_eq!(lab.read(&work, "scope/change"), "version two\n");
    assert_eq!(lab.on_main("scope/change"), "initial");

    let selected = trial(&lab, &work, &["end", "1"]);
    assert_eq!(selected["sync"]["base"], lab.main_commit());
    assert_eq!(lab.read(&work, "peer"), "new peer\n");
    assert_eq!(lab.read(&work, "scope/change"), "version one\n");
    assert_eq!(lab.aigit(&work, &["hold", "--list"])["held"], true);
    trial(&lab, &work, &["go", "2"]);
    assert_eq!(lab.read(&work, "peer"), "new peer\n");
    assert_eq!(lab.read(&work, "scope/change"), "version two\n");
    trial(&lab, &work, &["end", "2"]);
    let end = trial(&lab, &work, &["end", "--land", "-m", "second approach"]);
    assert_eq!(end["outcome"], "chosen");
    assert_eq!(end["land"]["entry"]["state"], "landed");
    assert_eq!(lab.aigit(&work, &["hold", "--list"])["held"], false);
    assert_eq!(lab.on_main("scope/change"), "version two");
    assert_eq!(lab.on_main("peer"), "new peer");

    lab.git(&lab.repo, &["gc"]);
    let history = lab.aigit(&work, &["line", "scope"]);
    let entries = history["entries"].as_array().unwrap();
    let original = entries.iter().find(|e| e["commit"] == base).unwrap();
    let choices = original["experiments"].as_array().unwrap();
    assert_eq!(choices[0]["number"], 1);
    assert_eq!(choices[0]["result"], "first result");
    assert!(choices.iter().all(|e| e["number"] != 2));
    let commit = choices[0]["commit"].as_str().unwrap();
    assert_eq!(
        lab.git(&work, &["show", &format!("{commit}:scope/change")]),
        "version one"
    );
}

#[test]
fn go_and_discard_save_work_before_overwriting_it() {
    let lab = setup("autosave");
    let work = lab.connect("work");
    let start = trial(&lab, &work, &["start"]);
    lab.write(&work, "scope/change", "unsaved before go\n");
    let go = trial(&lab, &work, &["go", "0"]);
    assert_eq!(go["auto_saved"], 1);
    assert_eq!(lab.read(&work, "scope/change"), "initial\n");

    lab.write(&work, "scope/change", "unsaved before discard\n");
    let end = trial(&lab, &work, &["end", "--none"]);
    assert_eq!(end["auto_saved"], 2);
    assert_eq!(lab.read(&work, "scope/change"), "initial\n");
    let list = trial(&lab, &work, &[]);
    assert_eq!(list["experiments"][0]["outcome"], "none");
    for (n, content) in [(1, "unsaved before go"), (2, "unsaved before discard")] {
        let id = start["experiment"].as_str().unwrap();
        assert_eq!(
            lab.git(
                &work,
                &[
                    "show",
                    &format!("refs/aigit-line/try/{id}/{n}:scope/change")
                ]
            ),
            content
        );
    }
}

#[test]
fn active_experiments_block_uninstall_and_missing_hold_warns_once() {
    let lab = setup("status");
    let denied = lab.aigit_raw(&lab.repo, &["line", "try", "start"], &[], None);
    assert_eq!(
        denied.json["error"], "main_checkout",
        "{} {}",
        denied.out, denied.err
    );
    let work = lab.connect("work");
    lab.aigit(&work, &["line", "install"]);
    let start = trial(&lab, &work, &["start"]);
    let plugin = |report: Value| {
        report["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|plugin| plugin["name"] == "line")
            .unwrap()
            .clone()
    };
    let status = plugin(lab.aigit(&work, &["status"]));
    assert_eq!(status["notifications"][0]["id"], start["experiment"]);
    assert_eq!(status["alarm_count"], 0);
    let denied = lab.aigit_raw(&work, &["line", "uninstall"], &[], None);
    assert_eq!(denied.json["error"], "experiment_active");
    lab.aigit(
        &work,
        &["hold", "--release", start["hold"].as_str().unwrap()],
    );
    let status = plugin(lab.aigit(&work, &["status"]));
    assert_eq!(status["alarms"][0]["kind"], "experiment_hold_missing");
    let status = plugin(lab.aigit(&work, &["status"]));
    assert_eq!(status["alarm_count"], 0);
    trial(&lab, &work, &["end", "--none"]);
    assert_eq!(lab.aigit(&work, &["line", "uninstall"])["installed"], false);
}

#[test]
fn stale_warning_is_reported_once_per_saved_version() {
    let lab = setup("stale");
    let work = lab.connect("work");
    let date = [
        ("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z"),
        ("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z"),
    ];
    let start = lab.aigit_raw(&work, &["line", "try", "start"], &date, None);
    assert_eq!(start.code, 0, "{} {}", start.out, start.err);
    let status = lab.aigit(&work, &["line", "status"]);
    assert_eq!(status["alarms"][0]["kind"], "experiment_stale");
    assert_eq!(
        lab.aigit(&work, &["line", "status"])["alarms"],
        serde_json::json!([])
    );

    lab.write(&work, "scope/change", "new result\n");
    let save = lab.aigit_raw(&work, &["line", "try", "save"], &date, None);
    assert_eq!(save.code, 0, "{} {}", save.out, save.err);
    assert_eq!(
        lab.aigit(&work, &["line", "status"])["alarms"][0]["kind"],
        "experiment_stale"
    );
    assert_eq!(
        lab.aigit(&work, &["line", "status"])["alarms"],
        serde_json::json!([])
    );
    trial(&lab, &work, &["end", "--none"]);
}

/// 后台从 `.git` 目录叫登记和状态，不能要求工作目录。
#[test]
fn registration_and_status_work_from_the_git_directory() {
    let lab = setup("center");
    let center = lab.repo.join(".git");
    let on = lab.aigit(&center, &["line", "install"]);
    assert_eq!(on["changed"], true, "{on}");
    assert_eq!(lab.aigit(&center, &["line", "status"])["installed"], true);
    let denied = lab.aigit_raw(&center, &["line"], &[], None);
    assert_eq!(denied.json["error"], "not_a_worktree", "{}", denied.out);
    assert_eq!(lab.aigit(&center, &["line", "uninstall"])["changed"], true);
}
