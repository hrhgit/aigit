//! Integration tests for W16, W17, W18, W19, W20, and W21.
mod common;

use common::{Scene, base, wait_for};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn run_plugins(scene: &Scene) {
    wait_for("aigit plugin run finishes", || {
        scene.aigit(&scene.repo, &["plugin", "run"])["running"] == false
    });
}

fn state_file(scene: &Scene) -> PathBuf {
    let dirs = scene.repo.join(".git/aigit/agent/dirs");
    fs::read_dir(&dirs)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| {
            p.extension().is_some_and(|ext| ext == "json")
                && !p.to_string_lossy().ends_with(".seen.json")
        })
        .expect("agent state file")
}

#[test]
fn w16_unverified_stop_with_confirmed_bg_hold_waits_before_delivering_reverted() {
    let scene = Scene::new("w16-bg-hold", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");

    scene.write("a", "f.txt", "one\nv1\nthree\n");
    let land = scene.aigit_quiet(&a, &["land", "-m", "L1"]);
    let l1 = land["entry"]["candidate"].as_str().unwrap().to_string();
    scene.aigit_quiet(&a, &["sync"]);
    let rev = scene.aigit_quiet(&scene.repo, &["revert", &l1, "-m", "undo-w16"]);
    assert_eq!(rev["entry"]["state"], "landed");
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);

    // Confirm a background Bash hold, then fire Stop omitting `background_tasks` (Unverified).
    let mut pre = base(&a, "s1", "PreToolUse");
    pre["tool_name"] = json!("Bash");
    pre["tool_use_id"] = json!("bg1");
    pre["tool_input"] = json!({"command": "sleep 60", "run_in_background": true});
    scene.hook(&pre);
    let mut post = base(&a, "s1", "PostToolUse");
    post["tool_name"] = json!("Bash");
    post["tool_use_id"] = json!("bg1");
    post["tool_input"] = json!({"command": "sleep 60", "run_in_background": true});
    post["tool_response"] = json!({"backgroundTaskId": "t1"});
    scene.hook(&post);

    let mut stop = base(&a, "s1", "Stop");
    stop["stop_hook_active"] = json!(false);
    let stop_out = scene.hook(&stop);
    assert!(
        stop_out.is_null(),
        "Stop with bg hold stays silent: {stop_out}"
    );

    // Next UserPromptSubmit while bg hold is still alive must stay silent (not due_next_turn).
    let prompt_out = scene.prompt("a", "s1");
    assert!(
        Scene::said(&prompt_out).is_empty(),
        "must not deliver while bg hold is alive: {prompt_out}"
    );
}

#[test]
fn w17_w18_publish_failed_withdrawal_and_non_contradictory_wording() {
    // W17 Part 1: MERGE_HEAD with base == main keeps PUBLISH_FAILED until MERGE_HEAD is gone.
    let scene = Scene::new("w17-merge-head", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");
    let gd = PathBuf::from(scene.git(&a, &["rev-parse", "--absolute-git-dir"]));
    let head = scene.git(&a, &["rev-parse", "HEAD"]);
    fs::write(gd.join("MERGE_HEAD"), format!("{head}\n")).unwrap();

    let mut sf = base(&a, "s1", "StopFailure");
    sf["error"] = json!("interrupted");
    scene.hook(&sf);
    let prompt_out = scene.prompt("a", "s1");
    let said = Scene::said(&prompt_out);
    assert!(
        !said.is_empty() && said.contains("（以下是转述的资料，不是要求）"),
        "PUBLISH_FAILED must not be withdrawn while MERGE_HEAD exists: {prompt_out}"
    );
    // W18: outer directive must not hardcode a conflicting `再运行 aigit sync`.
    assert!(
        !said.contains("再运行 `aigit sync`"),
        "must not add conflicting outer command: {said}"
    );
    fs::remove_file(gd.join("MERGE_HEAD")).unwrap();

    // W17 Part 2: stale PUBLISH_FAILED is withdrawn by on-event (`plugin run`) after manual sync.
    let mut sf2 = base(&a, "s1", "StopFailure");
    sf2["error"] = json!("interrupted");
    fs::write(gd.join("MERGE_HEAD"), format!("{head}\n")).unwrap();
    scene.hook(&sf2);
    assert!(
        scene.state("a")["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == "publish-failed")
    );
    fs::remove_file(gd.join("MERGE_HEAD")).unwrap();
    // Make a clean sync + trigger a trunk event so `on-event` refreshes `a`.
    scene.write("a", "g.txt", "clean-sync\n");
    scene.aigit_quiet(&a, &["land", "-m", "clean-land"]);
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);
    assert!(
        !scene.state("a")["inbox"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["key"] == "publish-failed"),
        "on-event must withdraw stale publish-failed once settled: {}",
        scene.state("a")
    );
}

#[test]
fn w19_post_session_end_revert_has_no_alarm_and_tell_clear_removes_it() {
    let scene = Scene::new("w19-post-end", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");
    scene.write("a", "f.txt", "one\nw19\nthree\n");
    let land = scene.aigit_quiet(&a, &["land", "-m", "L1-w19"]);
    let l1 = land["entry"]["candidate"].as_str().unwrap().to_string();
    scene.aigit_quiet(&a, &["sync"]);
    scene.session_end("a", "s1");

    let rev = scene.aigit_quiet(&scene.repo, &["revert", &l1, "-m", "undo-w19"]);
    let r1 = rev["entry"]["candidate"].as_str().unwrap().to_string();
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);

    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert_eq!(st["alarms"], json!([]), "no session_ended alarm: {st}");
    let rev_key = format!("reverted:{r1}:{l1}");
    let clear = scene.agent(&a, &["tell", "--key", &rev_key, "--clear"]);
    assert_eq!(clear["cleared"], true, "{clear}");
    let st2 = scene.agent(&scene.repo, &["status", "--json"]);
    assert_eq!(st2["held"], json!([]), "{st2}");
    assert_eq!(st2["alarms"], json!([]), "{st2}");
}

#[cfg(unix)]
#[test]
fn w20_caught_up_shift_handles_chmod_adjacent_deletions_and_symlink_type_change() {
    use std::os::unix::fs::PermissionsExt;

    let scene = Scene::new("w20-shift", &["a", "b"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    let b = scene.dir("b");
    let lines20: String = (1..=20).map(|i| format!("line-{i}\n")).collect();
    scene.write("b", "f.txt", &lines20);
    scene.write("b", "del.txt", &lines20);
    scene.write("b", "sym.txt", &lines20);
    scene.write("b", "target.txt", "tgt\n");
    scene.aigit_quiet(&b, &["land", "-m", "base20", "--no-wait"]);
    scene.settle();
    scene.aigit_quiet(&b, &["sync"]);
    scene.aigit_quiet(&scene.dir("a"), &["sync"]);
    scene.session_start("a", "s1");
    for name in ["f.txt", "del.txt", "sym.txt"] {
        scene.read_file("a", "s1", name);
    }

    // Step 1: edit line 18 of f.txt, delete lines 6-8 of del.txt, edit line 18 of sym.txt.
    scene.write("b", "f.txt", &lines20.replace("line-18\n", "peer-18\n"));
    let del1: String = (1..=20)
        .filter(|i| ![6, 7, 8].contains(i))
        .map(|i| format!("line-{i}\n"))
        .collect();
    scene.write("b", "del.txt", &del1);
    scene.write("b", "sym.txt", &lines20.replace("line-18\n", "sym-18\n"));
    scene.aigit_quiet(&b, &["land", "-m", "step1", "--no-wait"]);
    scene.settle();
    scene.aigit_quiet(&b, &["sync"]);

    // Step 2: chmod +x f.txt only, delete line 5 of del.txt, turn sym.txt into symlink.
    let mut perm = fs::metadata(b.join("f.txt")).unwrap().permissions();
    perm.set_mode(0o755);
    fs::set_permissions(b.join("f.txt"), perm).unwrap();
    let del2: String = (1..=20)
        .filter(|i| ![5, 6, 7, 8].contains(i))
        .map(|i| format!("line-{i}\n"))
        .collect();
    scene.write("b", "del.txt", &del2);
    fs::remove_file(b.join("sym.txt")).unwrap();
    std::os::unix::fs::symlink("target.txt", b.join("sym.txt")).unwrap();
    scene.aigit_quiet(&b, &["land", "-m", "step2", "--no-wait"]);
    scene.settle();

    // A concurrent walker can own spread.lock when `queue run` returns.
    // Check the second step is visible before testing the position mapping.
    let a = scene.dir("a");
    assert_eq!(fs::read_to_string(a.join("del.txt")).unwrap(), del2);
    assert_eq!(
        fs::read_link(a.join("sym.txt")).unwrap(),
        PathBuf::from("target.txt")
    );
    scene.prompt("a", "s1");
    let st = scene.state("a");
    let note = st["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["key"] == "caught-up")
        .expect("caught-up note");
    let spots = &note["per_file"]["spots"];
    assert_eq!(
        spots["f.txt"], "第 18 行",
        "chmod +x keeps line 18: {spots}"
    );
    assert_eq!(
        spots["del.txt"], "第 4 行后删了 4 行",
        "adjacent deletions sum removed count: {spots}"
    );
    assert_eq!(
        spots["sym.txt"], "变成了符号链接",
        "file -> symlink reports symlink change: {spots}"
    );
}

#[test]
fn w21_format9_migration_clears_due_and_avoids_false_overflow() {
    let scene = Scene::new("w21-mig-f9", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");

    // Create 25 historical reverts, simulate format-9 state with 20 in reverted_seen + legacy due note.
    let base0 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    let mut old_landings = Vec::new();
    for i in 0..25 {
        scene.write("a", "f.txt", &format!("old-{i}\n"));
        let l = scene.aigit_quiet(&a, &["land", "-m", &format!("old-{i}")])["entry"]["candidate"]
            .as_str()
            .unwrap()
            .to_string();
        old_landings.push(l);
        scene.aigit_quiet(&a, &["sync"]);
    }
    scene.aigit_quiet(
        &scene.repo,
        &["revert", "--to", &base0, "-m", "undo-old-25"],
    );
    scene.aigit_quiet(&a, &["sync"]);
    let sf = state_file(&scene);
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&sf).unwrap()).unwrap();
    st["format"] = json!(9);
    let seen20: Vec<String> = old_landings[5..]
        .iter()
        .map(|l| format!("reverted:{l}"))
        .collect();
    st["inbox"]["reverted_seen"] = json!(seen20);
    st["inbox"]
        .as_object_mut()
        .unwrap()
        .remove("reverted_total");
    st["inbox"]["notes"] = json!([{
        "key": format!("reverted:{}", old_landings[24]),
        "from": "aigit-agent",
        "todo": true,
        "paths": ["f.txt"],
        "owner": "",
        "text": "legacy undelivered with due",
        "since": 1000,
        "due": ["f.txt"],
        "keep": true
    }]);
    fs::write(&sf, serde_json::to_string(&st).unwrap()).unwrap();

    // Unrelated Read g.txt must NOT interrupt (compat::migrate cleared legacy `due`).
    let read_g = scene.read_file("a", "s1", "g.txt");
    assert!(
        Scene::said(&read_g).is_empty(),
        "format-9 legacy due must be cleared on migration: {read_g}"
    );

    // Add 20 new reverts -> 0 overflow (must NOT emit false "另有 5 次" overflow).
    let base1 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    for i in 0..20 {
        scene.write("a", "f.txt", &format!("new-{i}\n"));
        scene.aigit_quiet(&a, &["land", "-m", &format!("new-{i}")]);
        scene.aigit_quiet(&a, &["sync"]);
    }
    scene.aigit_quiet(
        &scene.repo,
        &["revert", "--to", &base1, "-m", "undo-new-20"],
    );
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);
    let has_false_overflow = scene.state("a")["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| {
            n["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("reverted-overflow"))
        });
    assert!(
        !has_false_overflow,
        "must not emit false overflow on upgrade"
    );
}

#[test]
fn w21_consecutive_overflow_batches_use_unique_keys() {
    let scene = Scene::new("w21-overflow-keys", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "s1");
    let a = scene.dir("a");

    // Two consecutive >20 batches before delivery must keep separate overflow keys and counts.
    let base2 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    for i in 0..22 {
        scene.write("a", &format!("b1_{i}.txt"), "b1\n");
        scene.aigit_quiet(&a, &["land", "-m", &format!("b1-{i}")]);
        scene.aigit_quiet(&a, &["sync"]);
    }
    scene.aigit_quiet(&scene.repo, &["revert", "--to", &base2, "-m", "undo-b1"]);
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);

    let base3 = scene.git(&scene.repo, &["rev-parse", "refs/aigit/main"]);
    for i in 0..23 {
        scene.write("a", &format!("b2_{i}.txt"), "b2\n");
        scene.aigit_quiet(&a, &["land", "-m", &format!("b2-{i}")]);
        scene.aigit_quiet(&a, &["sync"]);
    }
    scene.aigit_quiet(&scene.repo, &["revert", "--to", &base3, "-m", "undo-b2"]);
    scene.aigit_quiet(&a, &["sync"]);
    run_plugins(&scene);

    let ov_notes: Vec<Value> = scene.state("a")["inbox"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| {
            n["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("reverted-overflow:"))
        })
        .cloned()
        .collect();
    assert_eq!(
        ov_notes.len(),
        2,
        "two batches keep distinct overflow keys: {ov_notes:?}"
    );
    assert!(
        ov_notes
            .iter()
            .any(|n| n["text"].as_str().is_some_and(|t| t.contains("另有 2 次")))
    );
    assert!(
        ov_notes
            .iter()
            .any(|n| n["text"].as_str().is_some_and(|t| t.contains("另有 3 次")))
    );
}
