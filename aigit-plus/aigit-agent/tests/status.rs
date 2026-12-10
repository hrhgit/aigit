//! `aigit-agent status` top-level alarm attribution, current-directory-first
//! ordering, and state-file vs `status` consistency for undelivered notes.

mod common;

use common::{Scene, undelivered};
use serde_json::Value;
use std::fs;
use std::process::Command;

fn run_plugin_status(scene: &Scene, dir: &str) -> Value {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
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

    // Real `aigit status` text output in `a` adds the `目录 b：` prefix once.
    let mut aigit_st = Command::new(common::bin_dir().join("aigit"));
    aigit_st.arg("-C").arg(scene.dir("a")).arg("status");
    scene.env(&mut aigit_st);
    let st_out = aigit_st.output().unwrap();
    assert!(st_out.status.success(), "{st_out:?}");
    let st_text = String::from_utf8_lossy(&st_out.stdout);
    assert!(
        st_text.contains("目录 b："),
        "`aigit status` in `a` must show `目录 b：` for `b`'s alarm:\n{st_text}"
    );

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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aigit-agent"));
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
/// when the agent touches that file, so `aigit agent status` (both `--json`
/// `held` and text count) must match the number of pending notes in the state
/// file even after the turn ends idle or stays quiet past `alarmAfter`.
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

    // Wait past `alarmAfter` (1s) so `is_idle_without_work` would also trigger by time.
    std::thread::sleep(std::time::Duration::from_secs(2));

    // Also attach a second pending note via `tell` on `g.txt` -> 2 pending notes in state file.
    scene.agent(
        &scene.dir("a"),
        &[
            "tell",
            "--key",
            "extra-note",
            "--path",
            "g.txt",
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
        "idle status must still report caught-up stored in inbox.notes: {held:?}"
    );
    let txt = run_status_text(&scene, "a");
    assert!(
        txt.contains("2 条话没送"),
        "text status must match state file pending count (2):\n{txt}"
    );

    // Next turn: touching `f.txt` still delivers `caught-up`, dropping count from 2 to 1.
    let said = Scene::said(&scene.edit("a", "sa", "f.txt", "one\nfrom b\nthree\nedit a\n"));
    assert!(
        said.contains("刚被主干的新内容改过"),
        "caught-up must still be delivered on the next turn: {said}"
    );
    assert_eq!(count_pending_in_state(&scene.state("a")), 1);
    assert_eq!(undelivered(&scene, "a").len(), 1);
    let txt1 = run_status_text(&scene, "a");
    assert!(
        txt1.contains("1 条话没送"),
        "text status must drop to 1 after caught-up delivery:\n{txt1}"
    );

    // SessionEnd drops remaining plain notes in the state file; status drops to 0.
    scene.session_end("a", "sa");
    assert_eq!(count_pending_in_state(&scene.state("a")), 0);
    assert!(undelivered(&scene, "a").is_empty());
    let txt0 = run_status_text(&scene, "a");
    assert!(
        txt0.contains("0 条话没送"),
        "text status must drop to 0 after SessionEnd:\n{txt0}"
    );
}
