use crate::common::{AFTER_B, BAD, FIXED, Lab, OLD};
use serde_json::json;
use std::fs;
use std::time::Instant;

#[test]
fn whole_landings_are_parked_and_restored_with_the_fix_and_the_draft() {
    let lab = Lab::new("full-cycle");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let c = lab.connect("c");
    let first = lab.land(&a, &[("api.txt", BAD), ("a-extra.txt", "from A\n")]);
    lab.aigit(&a, &["hold", "author-still-on-own-landing", "--for", "900"]);
    let second = lab.land(&b, &[("api.txt", AFTER_B), ("b-extra.txt", "from B\n")]);
    lab.write(&b, "draft.txt", "unfinished B\n");
    let a_before = lab.read(&a, "api.txt");
    let b_before = lab.read(&b, "api.txt");
    lab.install();
    lab.fast();
    lab.wait("failure notification starts parking", || {
        lab.count("Aigit-Park") == 1
    });
    lab.settle();
    let state = lab.status();
    assert_eq!(
        state["parks"][0]["parked"],
        json!([first, second]),
        "{state}"
    );
    assert!(lab.compiled(&lab.main_commit()));
    assert_eq!(lab.read(&a, "api.txt"), a_before);
    assert_eq!(a_before, BAD);
    assert_eq!(lab.read(&b, "api.txt"), b_before);
    assert_eq!(lab.read(&c, "api.txt"), OLD);
    assert!(a.join("a-extra.txt").is_file() && b.join("b-extra.txt").is_file());
    assert!(!c.join("a-extra.txt").exists() && !c.join("b-extra.txt").exists());
    assert!(lab.hold(&a) && lab.hold(&b));
    assert!(!lab.hold(&c));
    lab.aigit(&a, &["hold", "--release", "author-still-on-own-landing"]);
    let key = format!("aigit-test:repair:{first}");
    lab.wait("test plugin hands the repair to the author", || {
        lab.tells().lines().any(|line| line.contains(&key))
    });
    let tells = lab.tells();
    assert!(
        tells
            .lines()
            .any(|line| line.starts_with(a.to_str().unwrap()) && line.contains(&key))
    );
    assert!(
        !tells
            .lines()
            .any(|line| line.starts_with(b.to_str().unwrap()) && line.contains(&key))
    );
    lab.land(&c, &[("progress.txt", "C kept working\n")]);
    assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
    lab.repair(&a);
    lab.wait("version event starts restoration", || {
        lab.count("Aigit-Unpark") == 1
    });
    lab.settle();
    assert!(lab.compiled(&lab.main_commit()));
    assert_eq!(lab.status()["parks"], json!([]));
    assert!(!lab.hold(&a) && !lab.hold(&b));
    for dir in [&a, &b, &c] {
        assert_eq!(
            lab.read(dir, "api.txt"),
            FIXED.replace("beta=initial", "beta=landed")
        );
        assert_eq!(lab.read(dir, "progress.txt"), "C kept working\n");
        assert_eq!(lab.read(dir, "a-extra.txt"), "from A\n");
        assert_eq!(lab.read(dir, "b-extra.txt"), "from B\n");
    }
    assert_eq!(lab.read(&b, "draft.txt"), "unfinished B\n");
    assert_eq!(lab.count("Aigit-Park"), 1);
    assert_eq!(lab.count("Aigit-Unpark"), 1);
}

pub(super) fn save_backfill(lab: &Lab, author: &std::path::Path) {
    lab.write(author, "api.txt", FIXED);
    lab.write(author, "unfinished.txt", "work in progress\n");
    lab.config("aigit.recordAfter", "1");
    lab.wait("background version", || {
        lab.aigit(&lab.repo, &["queue", "run"]);
        let status = lab.aigit(author, &["status", "--no-plugins"]);
        status["status"]["version"]["labels"]["recorded-by"] == "backfill"
    });
}

#[test]
fn a_backfill_is_saved_but_must_not_restore_an_unfinished_draft() {
    let lab = Lab::new("backfill");
    let author = lab.connect("author");
    lab.land(&author, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    lab.reconcile();
    assert!(lab.hold(&author));
    let parked = lab.main_commit();
    save_backfill(&lab, &author);
    lab.reconcile();
    assert_eq!(lab.main_commit(), parked);
    assert!(lab.hold(&author));
    assert_eq!(
        lab.status()["parks"][0]["attempt"]["problem"]["reason"],
        "backfill"
    );
    assert_eq!(lab.read(&author, "unfinished.txt"), "work in progress\n");
    fs::remove_file(author.join("unfinished.txt")).unwrap();
    lab.aigit(&author, &["publish"]);
    lab.reconcile();
    assert_eq!(lab.count("Aigit-Unpark"), 1);
    assert_eq!(lab.on_main("api.txt"), FIXED.trim_end());
    assert!(!lab.repo.join("unfinished.txt").exists());
}

#[test]
fn bad_removal_is_read_only_and_preserves_the_normal_notice() {
    let lab = Lab::new("still-broken");
    let a = lab.connect("a");
    let c = lab.connect("c");
    let bad = lab.land(&a, &[("api.txt", BAD)]);
    let main = lab.land(&c, &[("caller.txt", "call=new\n")]);
    lab.fast();
    lab.enable();
    let result = lab.park(&["check"]);
    assert_eq!(result["problem"]["reason"], "judge", "{result}");
    assert_eq!(
        result["problem"]["data"]["judge"]["new"][0]["path"],
        "caller.txt"
    );
    assert_eq!(lab.reconcile()["problem"]["reason"], "judge");
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.count("Aigit-Park"), 0);
    assert!(!lab.hold(&a));
    assert!(lab.tells().contains(&bad));
    assert!(!lab.tells().contains("aigit-test:repair:"));
}

#[test]
fn post_park_suite_failure_is_listed_without_a_second_repair_notice() {
    let lab = Lab::new("suite-failure");
    lab.config("aigit-test.report", "report.xml");
    let suite = lab.root.join("suite");
    lab.write_exec(&suite, r#"#!/bin/sh
if grep -q 'value=old' api.txt && grep -q 'requires new' progress.txt; then
    echo '<testsuite><testcase classname="api" name="secondary"><failure/></testcase></testsuite>' > report.xml
    exit 1
fi
echo '<testsuite><testcase classname="api" name="secondary"/></testsuite>' > report.xml
"#);
    lab.config("aigit-test.cmd", suite.to_str().unwrap());
    lab.aigit(&lab.repo, &["test", "run"]);
    let a = lab.connect("a");
    let c = lab.connect("c");
    let origin = lab.land(&a, &[("api.txt", BAD)]);
    lab.land(&c, &[("progress.txt", "requires new\n")]);
    lab.fast();
    let initial_notices = lab
        .tells()
        .lines()
        .filter(|line| line.contains("--todo"))
        .count();
    lab.aigit(&lab.repo, &["test", "install"]);
    lab.install();
    lab.wait("compile error is parked", || lab.count("Aigit-Park") == 1);
    let main = lab.main_commit();
    lab.wait(
        "suite runs on main advanced by park and its failure is listed",
        || {
            let state = lab.status();
            state["parks"][0]["tests"][0]["name"] == "api::secondary"
        },
    );
    lab.wait("repair notice", || {
        lab.tells().contains(&format!("aigit-test:repair:{origin}"))
    });
    lab.settle();
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.count("Aigit-Park"), 1);
    assert_eq!(
        lab.tells()
            .lines()
            .filter(|line| line.contains("--todo"))
            .count(),
        initial_notices + 1
    );
}

#[test]
fn healthy_tick_reads_one_status_and_does_not_touch_main_or_worktrees() {
    let lab = Lab::new("idle");
    let a = lab.connect("a");
    lab.write(&a, "draft.txt", "draft\n");
    let main = lab.main_commit();
    let head = lab.git(&a, &["rev-parse", "HEAD"]);
    lab.enable();
    lab.reconcile();
    let wrapper = lab.wrapper("printf '%s\n' \"$*\" >> \"$root/calls\"\nexec \"$real\" \"$@\"");
    let before = Instant::now();
    let count = 8;
    for _ in 0..count {
        let run = lab.through(&wrapper);
        assert_eq!(run.code, 0, "{run:?}");
    }
    let elapsed = before.elapsed();
    let calls = fs::read_to_string(lab.root.join("calls")).unwrap();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        vec!["test status --json"; count]
    );
    assert_eq!(lab.main_commit(), main);
    assert_eq!(lab.git(&a, &["rev-parse", "HEAD"]), head);
    assert_eq!(lab.read(&a, "draft.txt"), "draft\n");
    eprintln!(
        "idle park reconcile: {:?} each over {count} runs",
        elapsed / count as u32
    );
}

#[test]
fn published_dependency_is_held_even_without_a_shared_path() {
    let lab = Lab::new("dependent");
    let a = lab.connect("a");
    let d = lab.connect("d");
    lab.land(&a, &[("api.txt", BAD)]);
    lab.write(&d, "pending.txt", "call=new\n");
    lab.aigit(&d, &["publish"]);
    let before = lab.read(&d, "api.txt");
    lab.fast();
    lab.enable();
    let parked = lab.reconcile();
    assert!(parked["stopped"].is_string(), "{parked}");
    assert!(lab.hold(&d));
    assert_eq!(lab.read(&d, "api.txt"), before);
    assert_eq!(lab.read(&d, "pending.txt"), "call=new\n");
    assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
}

#[test]
fn restores_a_fixed_target_while_an_independent_baseline_error_remains() {
    let lab = Lab::new("independent-error");
    let support = lab.connect("support");
    let added = lab.land(&support, &[("support.txt", "needed by another target\n")]);
    let compile = lab.root.join("compile-independent");
    lab.write_exec(
        &compile,
        &format!(
            r#"#!/bin/sh
set -eu
'{}'
echo '{{"reason":"compiler-artifact","target":{{"name":"app"}}}}'
if ! test -f support.txt; then
    echo '{{"reason":"compiler-message","target":{{"name":"other"}},"message":{{"level":"error","message":"missing support","code":{{"code":"E0308"}},"spans":[{{"is_primary":true,"file_name":"support.txt","line_start":1,"column_start":1}}]}}}}'
    echo '{{"reason":"build-finished","success":false}}'
    exit 1
fi
"#,
            lab.root.join("compile").display()
        ),
    );
    lab.config("aigit-test.fastCmd", compile.to_str().unwrap());
    lab.fast();
    let author = lab.connect("author");
    lab.land(&author, &[("api.txt", BAD)]);
    lab.fast();
    lab.enable();
    assert!(lab.reconcile()["stopped"].is_string());

    lab.aigit(&lab.repo, &["revert", &added]);
    lab.settle();
    let baseline = lab.main_commit();
    lab.fast();
    let failures = lab.aigit(&lab.repo, &["test", "status"]);
    assert_eq!(
        failures["failures"][0]["items"][0]["path"], "support.txt",
        "{failures}"
    );

    lab.repair(&author);
    let returned = lab.reconcile();
    assert!(returned["unparked"].is_string(), "{returned}");
    assert_eq!(
        lab.git(&lab.repo, &["rev-parse", "refs/aigit/main^"]),
        baseline
    );
    assert_eq!(lab.on_main("api.txt"), FIXED.trim_end());
    assert!(!lab.hold(&author));
    assert_ne!(
        lab.git_try(
            &lab.repo,
            &["cat-file", "-e", "refs/aigit/main:support.txt"]
        )
        .code,
        0
    );
}

#[test]
fn daemon_rebuilds_lost_state_and_drop_releases_while_preserving_trunk() {
    let lab = Lab::new("lost-state");
    let a = lab.connect("a");
    let d = lab.connect("d");
    let origin = lab.land(&a, &[("api.txt", BAD)]);
    lab.write(&d, "pending.txt", "call=new\n");
    lab.aigit(&d, &["publish"]);
    lab.install();
    lab.fast();
    lab.wait("park commit", || lab.count("Aigit-Park") == 1);
    let key = format!("aigit-test:repair:{origin}");
    lab.wait("repair notice", || lab.tells().contains(&key));
    lab.settle();
    let main = lab.main_commit();
    let id = lab.id();
    let store = lab.data_dir().join("park");
    let record = store.join(format!("{id}.json"));
    fs::remove_file(&record).unwrap();
    if store.join("history.json").is_file() {
        fs::remove_file(store.join("history.json")).unwrap();
    }
    lab.aigit(&lab.repo, &["daemon", "run", "--once"]);
    lab.wait("journal rebuilt through daemon", || record.is_file());
    lab.settle();
    assert_eq!(lab.id(), id);
    assert!(lab.hold(&a) && lab.hold(&d));
    let journal: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(journal["dirs"].as_array().unwrap().len(), 2);

    assert_eq!(lab.park(&["drop", &id])["dropped"], id);
    lab.settle();
    assert_eq!(lab.status()["parks"], json!([]));
    assert!(!lab.hold(&a) && !lab.hold(&d));
    assert_eq!(lab.main_commit(), main);
    assert!(
        lab.tells()
            .lines()
            .any(|line| line.contains(&key) && line.contains("--clear"))
    );
    let repair = lab.aigit(&lab.repo, &["test", "repair-check", &origin]);
    assert_eq!(repair["state"], "abandoned", "{repair}");
    assert_eq!(lab.park(&["uninstall"])["installed"], false);
    assert!(
        lab.git_try(&lab.repo, &["config", "--get", "aigit-test.changed.park"])
            .code
            != 0
    );
}

#[test]
fn markdown_collision_keeps_current_document_and_does_not_extend_the_set() {
    let lab = Lab::new("markdown");
    let a = lab.connect("a");
    let b = lab.connect("b");
    let first = lab.land(&a, &[("api.txt", BAD), ("manual.md", "A wrote this\n")]);
    lab.land(
        &b,
        &[
            ("manual.md", "B rewrote it\n"),
            ("progress.txt", "B keeps going\n"),
        ],
    );
    lab.fast();
    lab.enable();
    let stopped = lab.reconcile();
    assert_eq!(stopped["parked"], json!([first]), "{stopped}");
    assert_eq!(lab.on_main("api.txt"), OLD.trim_end());
    assert_eq!(lab.on_main("manual.md"), "B rewrote it");
    assert_eq!(lab.on_main("progress.txt"), "B keeps going");
    assert!(!lab.hold(&b));
}

#[test]
fn stops_neither_the_local_landing_nor_the_remote_landing_it_touches() {
    let lab = Lab::new("remote");
    let a = lab.connect("a");
    let origin = lab.land(&a, &[("api.txt", BAD)]);
    let side = lab.root.join("side");
    lab.git(
        &lab.repo,
        &[
            "worktree",
            "add",
            "--detach",
            side.to_str().unwrap(),
            &origin,
        ],
    );
    lab.write(&side, "api.txt", AFTER_B);
    lab.git(&side, &["add", "api.txt"]);
    lab.git(&side, &["commit", "-qm", "remote\n"]);
    lab.git(
        &side,
        &[
            "commit",
            "--amend",
            "-qm",
            "remote\n\nAigit-Machine: remote-123 elsewhere",
        ],
    );
    let remote = lab.git(&side, &["rev-parse", "HEAD"]);
    let c = lab.connect("c");
    let main = lab.land(&c, &[("progress.txt", "unrelated\n")]);
    let integration = lab.root.join("integration");
    lab.git(
        &lab.repo,
        &[
            "worktree",
            "add",
            "--detach",
            integration.to_str().unwrap(),
            &main,
        ],
    );
    lab.git(
        &integration,
        &["merge", "--no-ff", "-m", "integrate remote", &remote],
    );
    let merged = lab.external(
        &integration,
        "extra",
        &[("progress.txt", "still unrelated\n")],
    );
    lab.fast();
    lab.enable();
    let result = lab.reconcile();
    assert_eq!(result["problem"]["reason"], "remote_landing", "{result}");
    assert_eq!(result["problem"]["data"], remote);
    assert_eq!(lab.main_commit(), merged);
    assert!(!lab.hold(&a));
    assert!(!lab.tells().contains("aigit-test:repair:"));
}
