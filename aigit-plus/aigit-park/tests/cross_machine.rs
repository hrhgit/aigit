use crate::common::{BAD, FIXED, Lab, OLD, PARK, plugin};
use aigit_plugin_kit::fsutil::lock_exclusive;
use aigit_plugin_kit::testing::TestRepo;
use serde_json::{Value, json};
use std::path::Path;

fn machine(lab: &Lab) -> String {
    let request = json!({"protocol":2, "op":"main"});
    let out = lab.aigit_raw(
        &lab.repo,
        &["request"],
        &[],
        Some(request.to_string().as_bytes()),
    );
    out.json["machine"].as_str().unwrap().to_owned()
}

fn round(lab: &Lab) -> Value {
    let result = lab.aigit(&lab.repo, &["multi", "run", "--once"]);
    lab.settle();
    result
}

fn pair(name: &str) -> (Lab, Lab) {
    let alpha = Lab::new(name);
    let remote = alpha.root.join("remote.git");
    let url = remote.to_str().unwrap();
    alpha.git(&alpha.repo, &["clone", "--bare", "-q", ".", url]);
    alpha.git(&alpha.repo, &["remote", "add", "origin", url]);
    let beta = Lab::setup(TestRepo::from_seed(
        "aigit-park-it",
        "author",
        PARK,
        &remote,
    ));
    let runner = machine(&alpha);
    assert_ne!(runner, machine(&beta));
    for (lab, id) in [(&alpha, "self"), (&beta, runner.as_str())] {
        for name in ["aigit-multi", "aigit-versions"] {
            lab.link_bin(plugin(name), name);
        }
        lab.config(
            "aigit-test.fastCmd",
            alpha.root.join("compile").to_str().unwrap(),
        );
        lab.aigit(&lab.repo, &["multi", "install", "origin"]);
        lab.aigit(&lab.repo, &["multi", "stop"]);
        lab.aigit(
            &lab.repo,
            &["test", "install", "--runner", id, "--environment", "ci"],
        );
        lab.settle();
    }
    (alpha, beta)
}

fn check_contents(lab: &Lab, dir: &Path, expected: &str) {
    assert_eq!(lab.read(dir, "api.txt"), expected);
    assert_eq!(
        lab.git(dir, &["write-tree"]),
        lab.git(&lab.repo, &["rev-parse", "refs/aigit/main^{tree}"])
    );
    assert_eq!(lab.git(dir, &["status", "--porcelain"]), "");
}

pub(super) fn observe_before_advance(lab: &Lab, author: &Path) {
    // multi invokes hooks in name order. This one only reads the actual hold
    // and the old trunk after the real park hook has answered.
    lab.write_exec(
        lab.bin_dir.join("aigit-zz-observe"),
        &format!(
            r#"#!/bin/sh
set -eu
cat > "$0.input"
git rev-parse refs/aigit/main > "$0.main"
"$AIGIT_EXE" -C '{}' hold --json > "$0.hold"
echo '{{"ok":true}}'
"#,
            author.display()
        ),
    );
    lab.config("aigit-multi.beforeAdvance.zz-observe", "v1");
}

#[test]
fn online_author_keeps_the_landing_until_the_repair_is_restored() {
    cycle(false, false);
}

#[test]
fn offline_author_keeps_the_landing_through_a_merge_on_reconnection() {
    cycle(true, false);
}

#[test]
fn author_who_cannot_reproduce_must_record_a_new_version() {
    cycle(false, true);
}

fn cycle(offline: bool, different_compiler: bool) {
    let (alpha, beta) = pair("two-centers");
    if different_compiler {
        beta.config("aigit-test.fastCmd", "true");
    }
    beta.install();
    let author = beta.connect("author");
    let bad = beta.land(&author, &[("api.txt", BAD)]);
    if different_compiler {
        beta.write(&author, "draft.txt", "before parking\n");
        beta.aigit(&author, &["publish"]);
    }
    round(&beta);
    round(&alpha);
    assert_eq!(
        alpha.main_commit(),
        bad,
        "{}",
        alpha.git(&alpha.repo, &["log", "--oneline", "-4", "refs/aigit/main"])
    );
    let observer = alpha.connect("observer");
    let clean = beta.connect("clean");
    let dependent = beta.connect("dependent");
    beta.write(&clean, "draft.txt", "independent\n");
    beta.aigit(&clean, &["publish"]);
    beta.write(&dependent, "pending.txt", "call=new\n");
    beta.aigit(&dependent, &["publish"]);
    if offline {
        beta.git(
            &beta.repo,
            &[
                "remote",
                "set-url",
                "origin",
                beta.root.join("missing.git").to_str().unwrap(),
            ],
        );
        assert_ne!(
            beta.aigit_raw(&beta.repo, &["multi", "run", "--once"], &[], None)
                .code,
            0
        );
        let other = beta.connect("other");
        beta.land(&other, &[("progress.txt", "offline progress\n")]);
    }
    let before = beta.main_commit();
    let author_tree = beta.git(&author, &["rev-parse", "HEAD^{tree}"]);
    let author_status = beta.git(&author, &["status", "--porcelain"]);
    observe_before_advance(&beta, &author);
    alpha.fast();
    alpha.install();
    round(&alpha);
    alpha.reconcile();
    alpha.wait("runner parks remote change", || {
        alpha.count("Aigit-Park") == 1
    });
    alpha.settle();
    let parked = alpha.main_commit();
    assert_eq!(alpha.status()["parks"][0]["parked"], json!([bad]));
    assert!(alpha.compiled(&parked));
    assert_eq!(alpha.on_main("api.txt"), OLD.trim_end());
    assert_eq!(alpha.read(&observer, "api.txt"), OLD);
    assert!(!alpha.hold(&observer));
    assert_eq!(beta.main_commit(), before);
    assert_eq!(beta.read(&author, "api.txt"), BAD);
    round(&alpha);
    if offline {
        beta.git(
            &beta.repo,
            &[
                "remote",
                "set-url",
                "origin",
                alpha.root.join("remote.git").to_str().unwrap(),
            ],
        );
    }
    if !offline && !different_compiler {
        // Reproduce a worker holding its lock across several sync rounds.
        // Lab::settle also waits for this lock, so drive those rounds directly.
        let worker = lock_exclusive(&beta.data_dir().join("park/worker.lock")).unwrap();
        for _ in 0..3 {
            let outcome = beta.aigit(&beta.repo, &["multi", "run", "--once"]);
            assert_eq!(outcome["advanced_main"], false, "{outcome}");
            assert_eq!(beta.main_commit(), before);
            assert_eq!(beta.read(&author, "api.txt"), BAD);
        }
        assert!(
            beta.aigit(&beta.repo, &["multi", "status"])["alarms"]
                .as_array()
                .unwrap()
                .iter()
                .any(|alarm| alarm["kind"] == "before_advance")
        );
        drop(worker);
    }
    let outcome = round(&beta);
    assert_eq!(outcome["advanced_main"], true, "{outcome}");
    assert_eq!(outcome["merged_main"], offline, "{outcome}");
    assert!(
        !beta.aigit(&beta.repo, &["multi", "status"])["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|alarm| alarm["kind"] == "before_advance")
    );
    let hook = beta.bin_dir.join("aigit-zz-observe");
    let input: Value =
        serde_json::from_str(&std::fs::read_to_string(hook.with_extension("input")).unwrap())
            .unwrap();
    let held: Value =
        serde_json::from_str(&std::fs::read_to_string(hook.with_extension("hold")).unwrap())
            .unwrap();
    assert_eq!(
        input,
        json!({"version":1,"from":before,"to":beta.main_commit()})
    );
    assert_eq!(
        std::fs::read_to_string(hook.with_extension("main"))
            .unwrap()
            .trim(),
        before
    );
    assert_eq!(
        held["holds"][0]["key"],
        format!("park-{}", &bad[..12]),
        "{held}"
    );
    assert_eq!(beta.on_main("api.txt"), OLD.trim_end());
    assert_eq!(beta.read(&author, "api.txt"), BAD);
    assert_eq!(
        beta.git(&author, &["rev-parse", "HEAD^{tree}"]),
        author_tree
    );
    assert_eq!(beta.git(&author, &["status", "--porcelain"]), author_status);
    assert!(beta.hold(&author));
    beta.wait("unaffected directory follows", || {
        !beta.hold(&clean) && beta.read(&clean, "api.txt") == OLD
    });
    assert_eq!(beta.read(&clean, "draft.txt"), "independent\n");
    if !different_compiler {
        assert!(beta.hold(&dependent));
        assert_eq!(beta.read(&dependent, "api.txt"), BAD);
    }
    let state = beta.status();
    assert_eq!(state["parks"][0]["commit"], parked, "{state}");
    assert_eq!(
        state["parks"][0]["author"],
        author.to_str().unwrap(),
        "{state}"
    );
    beta.wait("author receives the repair handoff", || {
        beta.tells().lines().any(|line| {
            line.starts_with(author.to_str().unwrap())
                && line.contains(&format!("aigit-test:repair:{bad}"))
        })
    });
    if different_compiler {
        let changed = beta.connect("new-main");
        beta.land(&changed, &[("progress.txt", "next\n")]);
        beta.reconcile();
        beta.settle();
        assert_eq!(beta.count("Aigit-Unpark"), 0);
        assert!(beta.hold(&author));
        assert_eq!(
            beta.status()["parks"][0]["attempt"]["problem"]["reason"],
            "author_version_required"
        );
        std::fs::remove_file(author.join("draft.txt")).unwrap();
    }
    beta.repair(&author);
    beta.wait("author restores the repaired landing", || {
        beta.count("Aigit-Unpark") == 1
    });
    beta.settle();
    let restored = beta.main_commit();
    assert_eq!(beta.on_main("api.txt"), FIXED.trim_end());
    let message = beta.git(&beta.repo, &["show", "-s", "--format=%B", &restored]);
    assert_eq!(message.contains("本机没能复现"), different_compiler);
    if !different_compiler {
        assert!(alpha.compiled(&restored));
    }
    assert!(!beta.hold(&author) && !beta.hold(&dependent));
    assert_eq!(beta.status()["parks"], json!([]));
    assert_eq!(alpha.count("Aigit-Unpark"), 0);
    round(&beta);
    round(&alpha);
    assert_eq!(alpha.main_commit(), restored);
    assert_eq!(alpha.status()["parks"], json!([]));
    assert_eq!(alpha.count("Aigit-Unpark"), 1);
    check_contents(&alpha, &observer, FIXED);
    check_contents(&beta, &author, FIXED);
    if offline {
        assert_eq!(alpha.on_main("progress.txt"), "offline progress");
    }
}

#[test]
fn uninstalled_peer_no_longer_advertises_parking() {
    let (alpha, beta) = pair("uninstall");
    alpha.install();
    beta.install();
    round(&beta);
    round(&alpha);
    beta.park(&["uninstall"]);
    for key in ["aigit-multi.fact.park", "aigit-multi.beforeAdvance.park"] {
        assert_ne!(beta.git_try(&beta.repo, &["config", "--get", key]).code, 0);
    }
    let author = beta.connect("author");
    let bad = beta.land(&author, &[("api.txt", BAD)]);
    round(&beta);
    round(&alpha);
    alpha.fast();
    alpha.settle();
    let check = alpha.park(&["check"]);
    assert_eq!(check["problem"]["reason"], "remote_landing", "{check}");
    assert_eq!(alpha.main_commit(), bad);
    assert!(!beta.hold(&author));
}

pub(super) fn remote_stop(name: &str, uninstall: bool) -> (Lab, Lab, std::path::PathBuf, String) {
    let (alpha, beta) = pair(name);
    beta.install();
    let author = beta.connect("author");
    let bad = beta.land(&author, &[("api.txt", BAD)]);
    round(&beta);
    round(&alpha);
    if uninstall {
        beta.park(&["uninstall"]);
    }
    alpha.fast();
    alpha.install();
    round(&alpha);
    alpha.reconcile();
    alpha.wait("remote stop", || alpha.count("Aigit-Park") == 1);
    alpha.settle();
    round(&alpha);
    (alpha, beta, author, bad)
}

#[test]
fn remote_join_returns_a_checked_repair_once_on_the_source_machine() {
    let (alpha, beta, author, bad) = remote_stop("remote-join", false);
    round(&beta);
    let fixer = alpha.connect("fixer");
    let id = &bad[..12];
    let unrelated = alpha.connect("unrelated");
    alpha.write(&unrelated, "api.txt", FIXED);
    let wrong = format!("park-join-{id}=other:{bad}");
    alpha.aigit(&unrelated, &["publish", "--label", &wrong]);
    let joined = alpha.aigit(&fixer, &["park", "join", id]);
    assert_eq!(joined["source"]["machine"], machine(&beta));
    assert_eq!(joined["source"]["landing"], bad);
    assert_eq!(joined["source"]["park"], alpha.main_commit());
    let source = beta.git(&beta.repo, &["show", "-s", "--format=%B", &bad]);
    assert!(source.contains(&format!(
        "Aigit-Version: {}",
        joined["source"]["version"].as_str().unwrap()
    )));
    assert!(source.contains(&format!(
        "Aigit-Change: {}",
        joined["source"]["change"].as_str().unwrap()
    )));
    assert_eq!(alpha.read(&fixer, "api.txt"), BAD);
    assert!(alpha.hold(&fixer));
    let again = alpha.aigit(&fixer, &["park", "join", id]);
    assert_eq!(again["version"], joined["version"]);
    round(&alpha);
    round(&beta);
    beta.reconcile();
    assert_eq!(beta.count("Aigit-Unpark"), 0);
    beta.write(&author, "author.txt", "author only\n");
    beta.aigit(&author, &["publish"]);
    alpha.write(&fixer, "fixer.txt", "fixer only\n");
    alpha.repair(&fixer);
    let repaired = alpha.aigit(&fixer, &["publish"]);
    round(&alpha);
    assert_eq!(alpha.count("Aigit-Unpark"), 0);
    round(&beta);
    beta.reconcile();
    beta.settle();
    assert_eq!(beta.count("Aigit-Unpark"), 1, "{}", beta.status());
    assert!(alpha.compiled(&beta.main_commit()));
    let message = beta.git(
        &beta.repo,
        &["show", "-s", "--format=%B", &beta.main_commit()],
    );
    assert!(message.contains(&format!(
        "Aigit-Park-Repair: {}:{} {}",
        machine(&alpha),
        repaired["status"]["change"]["id"].as_str().unwrap(),
        repaired["carried_version"].as_str().unwrap()
    )));
    assert_eq!(beta.on_main("author.txt"), "author only");
    assert_eq!(beta.on_main("fixer.txt"), "fixer only");
    assert_eq!(beta.on_main("api.txt"), FIXED.trim_end());
    round(&beta);
    round(&alpha);
    round(&beta);
    assert_eq!(alpha.main_commit(), beta.main_commit());
    assert_eq!(alpha.count("Aigit-Unpark"), 1);
    assert_eq!(beta.count("Aigit-Unpark"), 1);
    assert!(!alpha.hold(&fixer));
    assert!(!beta.hold(&author));
    let retry = alpha.aigit_raw(&fixer, &["park", "join", id], &[], None);
    assert_eq!(retry.json["error"], "not_found");
}

#[test]
fn offline_uninstall_requires_the_receiver_to_restore_the_hook() {
    let (_alpha, beta, author, bad) = remote_stop("stale-registration", true);
    for _ in 0..3 {
        assert_eq!(round(&beta)["advanced_main"], false);
        assert_eq!(beta.main_commit(), bad);
        assert_eq!(beta.read(&author, "api.txt"), BAD);
    }
    assert!(
        beta.aigit(&beta.repo, &["multi", "status"])["alarms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|alarm| alarm["kind"] == "before_advance")
    );
    beta.aigit(&beta.repo, &["park", "install"]);
    beta.settle();
    let outcome = round(&beta);
    assert_eq!(outcome["advanced_main"], true, "{outcome}");
    assert!(beta.hold(&author));
    assert_eq!(beta.read(&author, "api.txt"), BAD);
}

#[test]
fn offline_repair_of_a_parked_path_counts_even_if_the_author_cannot_reproduce() {
    let (alpha, beta, author, _) = remote_stop("offline-repair", false);
    beta.config("aigit-test.fastCmd", "true");
    beta.repair(&author);
    // Finish handling the offline version before reconnecting. A worker still
    // processing that event can deliberately defer the incoming advance.
    beta.settle();
    let outcome = round(&beta);
    assert_eq!(outcome["advanced_main"], true, "{outcome}");
    beta.reconcile();
    beta.settle();
    assert_eq!(beta.count("Aigit-Unpark"), 1, "{}", beta.status());
    assert_eq!(beta.on_main("api.txt"), FIXED.trim_end());
    round(&beta);
    round(&alpha);
    assert_eq!(alpha.main_commit(), beta.main_commit());
}

#[test]
fn author_can_supply_an_adaptation_assigned_on_the_runner() {
    let (alpha, beta) = pair("upgrade-owner");
    for lab in [&alpha, &beta] {
        lab.link_bin(plugin("aigit-card"), "aigit-card");
        lab.aigit(&lab.repo, &["card", "install"]);
    }
    let caller = alpha.connect("caller");
    alpha.land(&caller, &[("late.txt", "call=old\n")]);
    round(&alpha);
    round(&beta);
    beta.install();
    let author = beta.connect("author");
    let card = beta.aigit(
        &author,
        &["card", "new", "--goal", "upgrade", "--alters", "api"],
    );
    let bad = beta.land(&author, &[("api.txt", FIXED)]);
    let card_id = card["card"]["id"].as_str().unwrap();
    beta.aigit(&author, &["card", "done", card_id, "--result", "upgrade"]);
    round(&beta);
    round(&alpha);
    let cards = alpha.aigit(&alpha.repo, &["card", "ls", "--all"]);
    assert!(
        cards["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == card_id && c["landed"] == json!([bad])),
        "{cards}"
    );
    alpha.fast();
    alpha.install();
    round(&alpha);
    alpha.reconcile();
    alpha.wait("park upgrade", || alpha.count("Aigit-Park") == 1);
    round(&alpha);
    round(&beta);
    let state = beta.status();
    assert_eq!(
        state["parks"][0]["upgrade"]["targets"][caller.to_str().unwrap()],
        json!(["late.txt"]),
        "{state}"
    );
    assert_eq!(beta.count("Aigit-Unpark"), 0);
    beta.write(&author, "late.txt", "call=new\n");
    beta.aigit(&author, &["publish"]);
    beta.wait("author restores both changes", || {
        beta.count("Aigit-Unpark") == 1
    });
    round(&beta);
    round(&alpha);
    assert_eq!(alpha.main_commit(), beta.main_commit());
    assert_eq!(alpha.on_main("late.txt"), "call=new");
    assert_eq!(alpha.on_main("api.txt"), FIXED.trim_end());
    assert!(!alpha.tells().contains(&format!("park join {}", &bad[..12])));
}
