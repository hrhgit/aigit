//! `aigit-agent status` top-level alarm attribution, current-directory-first
//! ordering, and state-file vs `status` consistency for undelivered notes.

use crate::common;

use common::{Scene, undelivered};
use serde_json::Value;
use std::fs;
use std::process::Command;

fn run_plugin_status(scene: &Scene, dir: &str) -> Value {
    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.current_dir(scene.dir(dir))
        .args(["status", "--json"])
        .env("AIGIT_IN_PLUGIN_STATUS", "1");
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn status_top_level_alarms_keep_plain_text_and_prioritize_current_dir() {
    let scene = Scene::new("status-dir-order", &["a", "b"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    scene.session_start("a", "sa");
    scene.session_start("b", "sb");

    // Leave `b` with unlanded work and end its session -> `session_ended` alarm in `b`.
    scene.edit("b", "sb", "g.txt", "unlanded in b\n");
    scene.session_end("b", "sb");

    let val = run_plugin_status(&scene, "a");
    let top_alarms = val["alarms"].as_array().unwrap();
    assert_eq!(top_alarms.len(), 1, "{val}");
    let b_canon = fs::canonicalize(scene.dir("b")).unwrap();
    let a_canon = fs::canonicalize(scene.dir("a")).unwrap();
    let top_text = top_alarms[0]["text"].as_str().unwrap();
    assert!(
        !top_text.starts_with("目录 "),
        "top-level alarm text must stay plain (kernel adds directory prefix): {top_text}"
    );
    assert_eq!(
        fs::canonicalize(top_alarms[0]["dir"].as_str().unwrap()).unwrap(),
        b_canon,
        "top-level alarm must identify directory via `dir` field: {top_alarms:?}"
    );

    // Per-directory `dirs` entry for `b` keeps clean text without duplicate prefix.
    let b_dir = val["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["dir"]
                .as_str()
                .and_then(|p| fs::canonicalize(p).ok())
                .as_deref()
                == Some(b_canon.as_path())
        })
        .unwrap();
    assert!(
        !b_dir["alarms"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("目录 b："),
        "dirs[i].alarms should stay clean without redundant prefix: {b_dir}"
    );

    // Other directories are folded unless the caller asks for all details.
    let mut aigit_st = Command::new(common::bin_dir().join("aigit"));
    aigit_st.arg("-C").arg(scene.dir("a")).arg("status");
    scene.env(&mut aigit_st);
    let st_out = aigit_st.output().unwrap();
    assert!(st_out.status.success(), "{st_out:?}");
    let st_text = String::from_utf8_lossy(&st_out.stdout);
    assert!(st_text.contains("其他目录有 1 条警报"), "{st_text}");
    assert!(!st_text.contains("目录 b："), "{st_text}");
    let all = aigit_st.arg("--all").output().unwrap();
    assert!(all.status.success(), "{all:?}");
    let expanded = String::from_utf8_lossy(&all.stdout);
    assert_eq!(expanded.matches("目录 b：").count(), 1, "{expanded}");

    // When `a` also has an alarm, querying from `a` puts `a`'s alarm first.
    scene.edit("a", "sa", "f.txt", "unlanded in a\n");
    scene.session_end("a", "sa");
    let val2 = run_plugin_status(&scene, "a");
    let alarms2 = val2["alarms"].as_array().unwrap();
    assert_eq!(alarms2.len(), 2, "{val2}");
    assert_eq!(
        fs::canonicalize(alarms2[0]["dir"].as_str().unwrap()).unwrap(),
        a_canon,
        "current directory's alarm must appear first: {alarms2:?}"
    );
    assert_eq!(
        fs::canonicalize(alarms2[1]["dir"].as_str().unwrap()).unwrap(),
        b_canon,
        "other directory's alarm follows: {alarms2:?}"
    );
    for a in alarms2 {
        assert!(
            !a["text"].as_str().unwrap().starts_with("目录 "),
            "top-level alarm text must stay plain: {a}"
        );
    }
}

fn run_status_text(scene: &Scene, dir: &str) -> String {
    let mut cmd = Command::new(aigit_test_kit::cargo_bin!("aigit-agent"));
    cmd.current_dir(scene.dir(dir)).arg("status");
    scene.env(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn count_pending_in_state(state: &Value) -> usize {
    state["inbox"]["notes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|n| {
            let todo = n["todo"].as_bool().unwrap_or(false);
            let once = n["once"].as_bool().unwrap_or(false);
            let paths = n["paths"].as_array().map_or(0, Vec::len);
            if todo || once || paths == 0 {
                return n["said"].is_null();
            }
            let told: Vec<&str> = n["told"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            n["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|p| !told.contains(&p))
        })
        .count()
}

/// A `caught-up` note hung in `inbox.notes` is still delivered on the next turn
/// when the agent touches that file, so `dirs[].held` and text counts always
/// reflect the state file, while top-level `held` (forwarded to `aigit status`)
/// omits `caught-up` notes of dormant directories until the directory wakes up
/// for a new turn.
#[test]
fn status_held_count_matches_pending_notes_in_state_file_across_idle_and_delivery() {
    let scene = Scene::new("status-state-consistency", &["a", "b"]);
    scene.config("aigit-agent.alarmAfter", "1");

    // `a` reads `f.txt`; `b` updates `f.txt` and lands; `a` catches up.
    scene.session_start("a", "sa");
    scene.read_file("a", "sa", "f.txt");
    scene.edit("b", "sb", "f.txt", "one\nfrom b\nthree\n");
    assert!(scene.stop("b", "sb", Some(0), false).is_null());
    common::wait_caught_up(&scene, "a", "f.txt", "one\nfrom b\nthree\n");

    // `a` edits an unrelated file `g.txt`: hangs `caught-up(f.txt)` without delivering it.
    assert!(
        Scene::said(&scene.edit("a", "sa", "g.txt", "edit g\n")).is_empty(),
        "editing unrelated g.txt must not deliver caught-up(f.txt)"
    );
    // Turn ends and lands `g.txt` cleanly -> `a` becomes idle with no open change.
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    scene.settle();
    assert_eq!(scene.state("a")["session"]["idle"]["state"], "idle");

    // Wait past `alarmAfter` (1s) so `is_idle_without_work` also triggers by time.
    std::thread::sleep(std::time::Duration::from_secs(2));

    // Dormant directory with only `caught-up`: `dirs[].held` and text report 1,
    // while top-level `held` (for `aigit status`) is empty.
    assert_eq!(count_pending_in_state(&scene.state("a")), 1);
    let dir_held_1 = undelivered(&scene, "a");
    assert_eq!(dir_held_1.len(), 1, "dir held={dir_held_1:?}");
    assert_eq!(dir_held_1[0]["key"], "caught-up");
    let txt_only_cu = run_status_text(&scene, "a");
    assert!(
        txt_only_cu.contains("1 条话没送"),
        "text status must report 1 pending note in state file:\n{txt_only_cu}"
    );
    let full_idle = scene.agent(&scene.repo, &["status", "--json"]);
    assert!(
        full_idle["held"].as_array().unwrap().is_empty(),
        "top-level held must omit dormant dir caught-up: {full_idle}"
    );
    let plugin_idle = run_plugin_status(&scene, "a");
    assert!(
        plugin_idle["held"].as_array().unwrap().is_empty(),
        "plugin-mode top-level held must omit dormant dir caught-up: {plugin_idle}"
    );

    // Attach a `tell` note on `g.txt` -> 2 pending in state & `dirs[].held`,
    // while top-level `held` only carries the `tell` note (still omits dormant `caught-up`).
    scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "extra-note",
            "--path",
            "g.txt",
            "--to",
            "s1",
            "--text",
            "补充提示",
        ],
    );

    let pending_in_file = count_pending_in_state(&scene.state("a"));
    assert_eq!(pending_in_file, 2, "state={}", scene.state("a"));
    let held = undelivered(&scene, "a");
    assert_eq!(held.len(), pending_in_file, "held={held:?}");
    assert!(
        held.iter().any(|h| h["key"] == "caught-up"),
        "dirs[].held must still report caught-up stored in inbox.notes: {held:?}"
    );
    let txt = run_status_text(&scene, "a");
    assert!(
        txt.contains("2 条话没送"),
        "text status must match state file pending count (2):\n{txt}"
    );
    let top_with_tell = run_plugin_status(&scene, "a");
    let top_keys: Vec<&str> = top_with_tell["held"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["key"].as_str())
        .collect();
    assert_eq!(
        top_keys,
        vec!["extra-note"],
        "dormant top-level held must keep tell note and omit caught-up: {top_with_tell}"
    );

    // Start a new turn on an unrelated file -> directory is no longer dormant,
    // so top-level `held` now includes `caught-up` as well. Lift `alarmAfter`
    // first: a slow `status` (many git processes under `AIGIT_NO_LIB=1` or a
    // loaded machine) must not let the new turn count as dormant by time again.
    scene.config("aigit-agent.alarmAfter", "3600");
    let unrelated = scene.read_file("a", "sa", "src/lib.rs");
    assert!(Scene::said(&unrelated).is_empty(), "{unrelated}");
    assert!(
        scene.state("a")["session"]["idle"].is_null(),
        "new turn must clear idle state: {}",
        scene.state("a")
    );
    for (label, val) in [
        ("full", scene.agent(&scene.repo, &["status", "--json"])),
        ("plugin", run_plugin_status(&scene, "a")),
    ] {
        let keys: Vec<&str> = val["held"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|h| h["key"].as_str())
            .collect();
        assert_eq!(keys.len(), 2, "{label} active top-level held={val}");
        assert!(
            keys.contains(&"caught-up") && keys.contains(&"extra-note"),
            "{label} active top-level held must include caught-up: {val}"
        );
    }

    // Touching `f.txt` delivers `caught-up`, dropping counts from 2 to 1 everywhere.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\nfrom b\nthree\nedit a\n"));
    assert!(
        said.contains("刚被主干的新内容改过"),
        "caught-up must still be delivered on the next turn: {said}"
    );
    assert_eq!(count_pending_in_state(&scene.state("a")), 1);
    assert_eq!(undelivered(&scene, "a").len(), 1);
    assert_eq!(
        run_plugin_status(&scene, "a")["held"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let txt1 = run_status_text(&scene, "a");
    assert!(
        txt1.contains("1 条话没送"),
        "text status must drop to 1 after caught-up delivery:\n{txt1}"
    );

    // SessionEnd keeps explicitly addressed notes so their original recipient
    // can still confirm them later.
    scene.session_end("a", "sa");
    assert_eq!(count_pending_in_state(&scene.state("a")), 1);
    assert_eq!(undelivered(&scene, "a").len(), 1);
    assert!(
        run_plugin_status(&scene, "a")["held"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["key"] == "extra-note")
    );
    let txt0 = run_status_text(&scene, "a");
    assert!(
        txt0.contains("1 条话没送"),
        "text status must retain the explicitly addressed note after SessionEnd:\n{txt0}"
    );
}

#[test]
fn dormant_dir_landing_rejection_stays_in_top_level_held() {
    let scene = Scene::new("status-dormant-rejected", &["a"]);
    scene.config("aigit-agent.wake", "false");
    scene.pre_land("echo 'check failed' >&2; exit 1");

    scene.session_start("a", "sa");
    scene.edit("a", "sa", "f.txt", "rejected change\n");
    // `stop_hook_active = true` records the boundary rejection without blocking
    // delivery, leaving `land-failed:<entry>` pending while the session goes idle.
    let _ = scene.stop("a", "sa", Some(0), true);
    scene.settle();
    // End the session so the directory is dormant (`session.ended` is set) while
    // the todo `land-failed:<entry>` stays pending for the next session.
    scene.session_end("a", "sa");
    assert!(
        scene.state("a")["session"]["ended"].is_u64(),
        "session must be ended (dormant): {}",
        scene.state("a")
    );

    let dir_held = undelivered(&scene, "a");
    assert!(
        dir_held.iter().any(|h| {
            h["key"]
                .as_str()
                .is_some_and(|k| k.starts_with("land-failed:"))
        }),
        "dirs[].held must keep land-failed todo: {dir_held:?}"
    );
    for (label, val) in [
        ("full", scene.agent(&scene.repo, &["status", "--json"])),
        ("plugin", run_plugin_status(&scene, "a")),
    ] {
        let top = val["held"].as_array().unwrap();
        assert!(
            top.iter().any(|h| {
                h["key"]
                    .as_str()
                    .is_some_and(|k| k.starts_with("land-failed:"))
            }),
            "{label} top-level held must still keep dormant dir's land-failed todo: {val}"
        );
    }
}

#[test]
fn partial_plugin_remove_reports_missing_point_and_fix_command() {
    let scene = Scene::new("status-partial-reg", &["a"]);
    scene.agent(&scene.repo, &["install", "--json"]);
    assert_eq!(
        scene.agent(&scene.repo, &["status", "--json"])["installed"],
        true
    );

    scene.aigit_quiet(&scene.repo, &["plugin", "remove", "agent", "--status"]);
    let st = scene.agent(&scene.repo, &["status", "--json"]);
    assert_eq!(st["installed"], false, "{st}");
    assert_eq!(st["registration"]["any"], true, "{st}");
    assert_eq!(
        st["registration"]["missing"],
        serde_json::json!(["aigit.status"]),
        "{st}"
    );
    assert_eq!(st["registration"]["fix"], "aigit agent install");

    let txt = run_status_text(&scene, "a");
    assert!(
        txt.contains("登记不全")
            && txt.contains("aigit.status")
            && txt.contains("aigit agent install"),
        "{txt}"
    );
}
