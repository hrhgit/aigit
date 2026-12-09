//! `aigit-agent status` top-level alarm attribution, current-directory-first
//! ordering, and dormant workdir `caught-up` hiding.

mod common;

use common::{Scene, undelivered, wait_for};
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

/// Dormant workdir without `SessionEnd` or `idle` must hide `caught-up` in
/// `status` once it has no open change and has been quiet past `alarmAfter`,
/// while still warning if the agent resumes and edits without re-reading.
#[test]
fn dormant_workdir_without_session_end_or_idle_hides_caught_up_in_status() {
    let scene = Scene::new("dormant-caught-up", &["a", "b"]);
    scene.config("aigit-agent.alarmAfter", "3600");
    let dir_b = scene.dir("b");

    scene.read_file("b", "sb", "g.txt");
    scene.edit("a", "sa", "g.txt", "from a\n");
    assert!(scene.stop("a", "sa", Some(0), false).is_null());
    wait_for("b caught up", || {
        fs::read_to_string(dir_b.join("g.txt")).ok().as_deref() == Some("from a\n")
    });
    scene.prompt("b", "sb");
    assert!(
        undelivered(&scene, "b")
            .iter()
            .any(|h| h["key"] == "caught-up"),
        "active session must initially show caught-up"
    );

    scene.config("aigit-agent.alarmAfter", "1");
    wait_for(
        "dormant workdir without SessionEnd/idle hides stale caught-up",
        || undelivered(&scene, "b").is_empty(),
    );

    // Resuming later and editing g.txt without re-reading still warns.
    let said = Scene::said(&scene.edit("b", "sb", "g.txt", "from a\nb edit\n"));
    assert!(
        said.contains("刚被主干的新内容改过"),
        "resumed session must still be warned on edit: {said}"
    );
}
